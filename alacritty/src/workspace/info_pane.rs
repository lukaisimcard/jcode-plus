//! Sortable information pane views (Sessions, Graphics, Tasks, Diagnostics).

use std::cmp::Ordering;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::config::UiConfig;
use crate::display::color::Rgb;
use crate::display::{OverlayRect, OverlayTextLine};
use crate::workspace::layout::PaneRect;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InfoKind {
    Sessions,
    Tasks,
    Graphics,
    Diagnostics,
}

impl InfoKind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Sessions => "Sessions",
            Self::Tasks => "Tasks",
            Self::Graphics => "Images",
            Self::Diagnostics => "Diagnostics",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Sessions => Self::Tasks,
            Self::Tasks => Self::Graphics,
            Self::Graphics => Self::Diagnostics,
            Self::Diagnostics => Self::Sessions,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortOrder {
    Asc,
    Desc,
}

impl SortOrder {
    pub fn flip(self) -> Self {
        match self {
            Self::Asc => Self::Desc,
            Self::Desc => Self::Asc,
        }
    }

    pub fn arrow(self) -> &'static str {
        match self {
            Self::Asc => "^",
            Self::Desc => "v",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SortKey {
    Text(String),
    Number(i64),
}

impl Ord for SortKey {
    fn cmp(&self, other: &Self) -> Ordering {
        match (self, other) {
            (Self::Number(a), Self::Number(b)) => a.cmp(b),
            (Self::Text(a), Self::Text(b)) => a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()),
            (Self::Number(a), Self::Text(b)) => a.to_string().cmp(b),
            (Self::Text(a), Self::Number(b)) => a.cmp(&b.to_string()),
        }
    }
}

impl PartialOrd for SortKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Clone, Debug)]
pub struct InfoRow {
    pub cells: Vec<String>,
    pub sort_keys: Vec<SortKey>,
    pub payload: Option<String>,
}

#[derive(Clone, Debug)]
pub struct InfoContextSnapshot {
    pub open_tabs: usize,
    pub open_panes: usize,
    pub alt_scroll_locked: bool,
    pub active_images: Vec<(u32, u32, u32, usize, usize)>, // (id, w, h, cols, rows)
    pub jcode_home: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct InfoPane {
    pub kind: InfoKind,
    pub columns: Vec<&'static str>,
    pub col_widths: Vec<usize>,
    pub rows: Vec<InfoRow>,
    pub sort_col: usize,
    pub sort_order: SortOrder,
    pub filter: String,
    pub selected: usize,
    pub scroll_offset: usize,
    pub last_refresh: Instant,
    pub status_hint: String,
}

impl InfoPane {
    pub fn new(kind: InfoKind) -> Self {
        let mut pane = Self {
            kind,
            columns: Vec::new(),
            col_widths: Vec::new(),
            rows: Vec::new(),
            sort_col: 0,
            sort_order: SortOrder::Desc,
            filter: String::new(),
            selected: 0,
            scroll_offset: 0,
            last_refresh: Instant::now() - Duration::from_secs(60),
            status_hint: String::new(),
        };
        pane.configure_columns();
        pane
    }

    pub fn cycle_kind(&mut self, ctx: &InfoContextSnapshot) {
        self.kind = self.kind.next();
        self.sort_col = 0;
        self.sort_order = SortOrder::Desc;
        self.selected = 0;
        self.scroll_offset = 0;
        self.configure_columns();
        self.refresh(ctx);
    }

    fn configure_columns(&mut self) {
        match self.kind {
            InfoKind::Sessions => {
                self.columns = vec!["Name", "Title", "Model", "Msgs", "Updated"];
                self.col_widths = vec![12, 34, 20, 6, 16];
                self.sort_col = 4;
                self.sort_order = SortOrder::Desc;
            },
            InfoKind::Tasks => {
                self.columns = vec!["Session", "Status", "Priority", "Task"];
                self.col_widths = vec![12, 12, 10, 44];
                self.sort_col = 1;
                self.sort_order = SortOrder::Asc;
            },
            InfoKind::Graphics => {
                self.columns = vec!["ID", "Pixels", "Cells", "Status"];
                self.col_widths = vec![8, 14, 12, 24];
                self.sort_col = 0;
                self.sort_order = SortOrder::Asc;
            },
            InfoKind::Diagnostics => {
                self.columns = vec!["Metric", "Value", "Detail"];
                self.col_widths = vec![22, 18, 38];
                self.sort_col = 0;
                self.sort_order = SortOrder::Asc;
            },
        }
    }

    pub fn sort_by(&mut self, col: usize) {
        if col >= self.columns.len() {
            return;
        }
        if self.sort_col == col {
            self.sort_order = self.sort_order.flip();
        } else {
            self.sort_col = col;
            self.sort_order = SortOrder::Asc;
        }
        self.apply_sort();
    }

    pub fn cycle_sort_column(&mut self) {
        if self.columns.is_empty() {
            return;
        }
        self.sort_col = (self.sort_col + 1) % self.columns.len();
        self.apply_sort();
    }

    pub fn toggle_sort_order(&mut self) {
        self.sort_order = self.sort_order.flip();
        self.apply_sort();
    }

    pub fn apply_sort(&mut self) {
        let col = self.sort_col;
        let order = self.sort_order;
        self.rows.sort_by(|a, b| {
            let ka = a.sort_keys.get(col);
            let kb = b.sort_keys.get(col);
            let cmp = match (ka, kb) {
                (Some(x), Some(y)) => x.cmp(y),
                _ => Ordering::Equal,
            };
            match order {
                SortOrder::Asc => cmp,
                SortOrder::Desc => cmp.reverse(),
            }
        });
        if self.selected >= self.rows.len() {
            self.selected = self.rows.len().saturating_sub(1);
        }
    }

    pub fn move_selection(&mut self, delta: isize) {
        let len = self.filtered_indices().len();
        if len == 0 {
            self.selected = 0;
            return;
        }
        let next = (self.selected as isize + delta).clamp(0, len as isize - 1) as usize;
        self.selected = next;
    }

    pub fn selected_payload(&self) -> Option<&str> {
        let indices = self.filtered_indices();
        let idx = *indices.get(self.selected)?;
        self.rows.get(idx)?.payload.as_deref()
    }

    fn filtered_indices(&self) -> Vec<usize> {
        if self.filter.is_empty() {
            return (0..self.rows.len()).collect();
        }
        let needle = self.filter.to_ascii_lowercase();
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.cells.iter().any(|c| c.to_ascii_lowercase().contains(&needle)))
            .map(|(i, _)| i)
            .collect()
    }

    pub fn refresh_if_stale(&mut self, ctx: &InfoContextSnapshot) {
        if self.last_refresh.elapsed() >= Duration::from_secs(2) {
            self.refresh(ctx);
        }
    }

    pub fn refresh(&mut self, ctx: &InfoContextSnapshot) {
        self.last_refresh = Instant::now();
        self.rows.clear();
        match self.kind {
            InfoKind::Sessions => self.load_sessions(ctx),
            InfoKind::Tasks => self.load_tasks(ctx),
            InfoKind::Graphics => {
                for &(id, w, h, cols, rows) in &ctx.active_images {
                    self.rows.push(InfoRow {
                        cells: vec![
                            format!("#{id}"),
                            format!("{w}x{h}"),
                            format!("{cols}x{rows}"),
                            "Kitty GL Texture".to_string(),
                        ],
                        sort_keys: vec![
                            SortKey::Number(id as i64),
                            SortKey::Number((w as i64) * (h as i64)),
                            SortKey::Number((cols as i64) * (rows as i64)),
                            SortKey::Text("Kitty GL Texture".to_string()),
                        ],
                        payload: Some(format!("image:{id}")),
                    });
                }
            },
            InfoKind::Diagnostics => {
                let items = [
                    ("TERM_PROGRAM", "jcode+".to_string(), "Kitty graphics + OSC 9/99 enabled".to_string()),
                    ("Tabs Open", ctx.open_tabs.to_string(), "Ctrl+Shift+T new, Ctrl+Shift+D detach".to_string()),
                    ("Panes Open", ctx.open_panes.to_string(), "Ctrl+Shift+\\ or - to split".to_string()),
                    (
                        "Alt-Screen Scroll",
                        if ctx.alt_scroll_locked { "Raw Scrollback" } else { "App Mouse/Scroll" }.to_string(),
                        "Alt+Shift+S toggles Windows ConPTY wheel mode".to_string(),
                    ),
                    ("Graphics Protocol", "Kitty APC + U+10EEEE".to_string(), "OpenGL texture cache active".to_string()),
                ];
                for (m, v, d) in items {
                    self.rows.push(InfoRow {
                        cells: vec![m.to_string(), v.clone(), d.clone()],
                        sort_keys: vec![SortKey::Text(m.into()), SortKey::Text(v), SortKey::Text(d)],
                        payload: None,
                    });
                }
            },
        }
        self.apply_sort();
    }

    fn load_sessions(&mut self, ctx: &InfoContextSnapshot) {
        let Some(dir) = sessions_dir(ctx) else { return };
        let Ok(entries) = fs::read_dir(dir) else { return };

        let mut files: Vec<(SystemTime, PathBuf)> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
            .filter_map(|p| {
                let mtime = p.metadata().ok()?.modified().ok()?;
                Some((mtime, p))
            })
            .collect();
        files.sort_by(|a, b| b.0.cmp(&a.0));
        files.truncate(40);

        for (mtime, path) in files {
            let Ok(raw) = fs::read_to_string(&path) else { continue };
            let Ok(json) = serde_json::from_str::<Value>(&raw) else { continue };
            let name = json.get("short_name").and_then(|v| v.as_str()).unwrap_or("-").to_string();
            let title = json
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("(untitled)")
                .replace('\n', " ");
            let model = json.get("model").and_then(|v| v.as_str()).unwrap_or("-").to_string();
            let msgs = json.get("messages").and_then(|v| v.as_array()).map_or(0, |a| a.len()) as i64;
            let secs = mtime.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64;
            let age = format_age(mtime);
            let session_id = json
                .get("id")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();

            self.rows.push(InfoRow {
                cells: vec![name.clone(), title.clone(), model.clone(), msgs.to_string(), age],
                sort_keys: vec![
                    SortKey::Text(name),
                    SortKey::Text(title),
                    SortKey::Text(model),
                    SortKey::Number(msgs),
                    SortKey::Number(secs),
                ],
                payload: (!session_id.is_empty()).then(|| format!("jcode --resume {session_id}")),
            });
        }
    }

    fn load_tasks(&mut self, ctx: &InfoContextSnapshot) {
        let Some(dir) = sessions_dir(ctx) else { return };
        let Ok(entries) = fs::read_dir(dir) else { return };
        let mut files: Vec<(SystemTime, PathBuf)> = entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
            .filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
            .collect();
        files.sort_by(|a, b| b.0.cmp(&a.0));
        files.truncate(15);

        for (_, path) in files {
            let Ok(raw) = fs::read_to_string(&path) else { continue };
            let Ok(json) = serde_json::from_str::<Value>(&raw) else { continue };
            let session = json.get("short_name").and_then(|v| v.as_str()).unwrap_or("-").to_string();
            let Some(todos) = json.get("todos").and_then(|v| v.as_array()) else { continue };
            for t in todos {
                let status = t.get("status").and_then(|v| v.as_str()).unwrap_or("pending").to_string();
                let priority = t.get("priority").and_then(|v| v.as_str()).unwrap_or("normal").to_string();
                let name = t.get("name").and_then(|v| v.as_str()).unwrap_or("-").to_string();
                self.rows.push(InfoRow {
                    cells: vec![session.clone(), status.clone(), priority.clone(), name.clone()],
                    sort_keys: vec![
                        SortKey::Text(session.clone()),
                        SortKey::Text(status),
                        SortKey::Text(priority),
                        SortKey::Text(name),
                    ],
                    payload: None,
                });
            }
        }
    }

    /// Handle click inside pane; returns `true` if handled (e.g. header sort or row select).
    pub fn handle_click(&mut self, px: f32, py: f32, rect: PaneRect, cell_w: f32, cell_h: f32) -> bool {
        if !rect.contains(px, py) || cell_h <= 0.0 || cell_w <= 0.0 {
            return false;
        }
        let rel_row = ((py - rect.y) / cell_h).floor() as usize;
        let rel_col = ((px - rect.x) / cell_w).floor() as usize;

        // Row 1 is the column header row: clicking a column sorts by it.
        if rel_row == 1 {
            let mut cursor = 1usize;
            for (idx, &w) in self.col_widths.iter().enumerate() {
                if rel_col >= cursor && rel_col < cursor + w + 2 {
                    self.sort_by(idx);
                    return true;
                }
                cursor += w + 2;
            }
            return true;
        }

        // Row 2+ are data rows.
        if rel_row >= 2 {
            let row_idx = self.scroll_offset + (rel_row - 2);
            let visible = self.filtered_indices().len();
            if row_idx < visible {
                self.selected = row_idx;
            }
            return true;
        }
        true
    }

    pub fn render_overlay(
        &mut self,
        rect: PaneRect,
        cell_w: f32,
        cell_h: f32,
        focused: bool,
        config: &UiConfig,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) {
        let bg = config.colors.primary.background;
        let fg = config.colors.primary.foreground;
        let accent = if focused { config.colors.normal.cyan } else { config.colors.normal.blue };
        let header_bg = Rgb::new(
            bg.r.saturating_add(16),
            bg.g.saturating_add(16),
            bg.b.saturating_add(24),
        );
        let sel_bg = Rgb::new(
            bg.r.saturating_add(28),
            bg.g.saturating_add(34),
            bg.b.saturating_add(52),
        );

        // Background fill for info pane.
        rects.push(OverlayRect {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: rect.height,
            color: bg,
            alpha: 1.0,
        });

        let max_cols = (rect.width / cell_w.max(1.0)).floor() as usize;
        let max_rows = (rect.height / cell_h.max(1.0)).floor() as usize;
        if max_cols < 8 || max_rows < 3 {
            return;
        }

        // Row 0: Title + controls bar.
        rects.push(OverlayRect {
            x: rect.x,
            y: rect.y,
            width: rect.width,
            height: cell_h,
            color: header_bg,
            alpha: 1.0,
        });
        let sort_name = self.columns.get(self.sort_col).copied().unwrap_or("-");
        let title_line = format!(
            " [{}] Sort: {} {} | [k] View  [s] Col  [r] Order  [Enter] Action{}",
            self.kind.title(),
            sort_name,
            self.sort_order.arrow(),
            if self.status_hint.is_empty() { String::new() } else { format!(" | {}", self.status_hint) }
        );
        text.push(OverlayTextLine {
            x: rect.x,
            y: rect.y,
            text: truncate_chars(&title_line, max_cols),
            fg: accent,
            bg: header_bg,
        });

        // Row 1: Column headers with sort indicator.
        let col_header_bg = Rgb::new(bg.r.saturating_add(8), bg.g.saturating_add(8), bg.b.saturating_add(14));
        rects.push(OverlayRect {
            x: rect.x,
            y: rect.y + cell_h,
            width: rect.width,
            height: cell_h,
            color: col_header_bg,
            alpha: 1.0,
        });
        let mut header_str = String::from(" ");
        for (i, &col) in self.columns.iter().enumerate() {
            let w = self.col_widths.get(i).copied().unwrap_or(16);
            let label = if i == self.sort_col {
                format!("{col} {}", self.sort_order.arrow())
            } else {
                col.to_string()
            };
            header_str.push_str(&pad_clip(&label, w));
            header_str.push_str("  ");
        }
        text.push(OverlayTextLine {
            x: rect.x,
            y: rect.y + cell_h,
            text: truncate_chars(&header_str, max_cols),
            fg: config.colors.normal.yellow,
            bg: col_header_bg,
        });

        // Data rows.
        let indices = self.filtered_indices();
        let data_rows = max_rows.saturating_sub(2);
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if data_rows > 0 && self.selected >= self.scroll_offset + data_rows {
            self.scroll_offset = self.selected + 1 - data_rows;
        }

        for vis_i in 0..data_rows {
            let list_idx = self.scroll_offset + vis_i;
            let Some(&row_idx) = indices.get(list_idx) else { break };
            let row = &self.rows[row_idx];
            let y = rect.y + (vis_i + 2) as f32 * cell_h;
            let is_sel = list_idx == self.selected;
            let row_bg = if is_sel { sel_bg } else { bg };
            if is_sel {
                rects.push(OverlayRect { x: rect.x, y, width: rect.width, height: cell_h, color: row_bg, alpha: 1.0 });
            }
            let mut line = String::from(if is_sel { ">" } else { " " });
            for (i, cell) in row.cells.iter().enumerate() {
                let w = self.col_widths.get(i).copied().unwrap_or(16);
                line.push_str(&pad_clip(cell, w));
                line.push_str("  ");
            }
            text.push(OverlayTextLine {
                x: rect.x,
                y,
                text: truncate_chars(&line, max_cols),
                fg: if is_sel { config.colors.normal.white } else { fg },
                bg: row_bg,
            });
        }
    }
}

fn sessions_dir(ctx: &InfoContextSnapshot) -> Option<PathBuf> {
    if let Some(home) = &ctx.jcode_home {
        return Some(home.join("sessions"));
    }
    home::home_dir().map(|h| h.join(".jcode").join("sessions"))
}

fn format_age(mtime: SystemTime) -> String {
    let secs = mtime.elapsed().unwrap_or_default().as_secs();
    if secs < 60 {
        format!("{secs}s ago")
    } else if secs < 3600 {
        format!("{}m ago", secs / 60)
    } else if secs < 86400 {
        format!("{}h ago", secs / 3600)
    } else {
        format!("{}d ago", secs / 86400)
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn pad_clip(s: &str, width: usize) -> String {
    let mut out: String = s.chars().take(width).collect();
    let len = out.chars().count();
    if len < width {
        out.extend(std::iter::repeat_n(' ', width - len));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn info_pane_sorts_columns_asc_and_desc() {
        let mut pane = InfoPane::new(InfoKind::Graphics);
        pane.rows = vec![
            InfoRow {
                cells: vec!["#2".into(), "200x200".into(), "4x4".into(), "Kitty".into()],
                sort_keys: vec![SortKey::Number(2), SortKey::Number(40000), SortKey::Number(16), SortKey::Text("Kitty".into())],
                payload: None,
            },
            InfoRow {
                cells: vec!["#1".into(), "100x100".into(), "2x2".into(), "Kitty".into()],
                sort_keys: vec![SortKey::Number(1), SortKey::Number(10000), SortKey::Number(4), SortKey::Text("Kitty".into())],
                payload: None,
            },
        ];
        pane.sort_col = 0;
        pane.sort_order = SortOrder::Asc;
        pane.apply_sort();
        assert_eq!(pane.rows[0].cells[0], "#1");

        pane.sort_by(0);
        assert_eq!(pane.sort_order, SortOrder::Desc);
        assert_eq!(pane.rows[0].cells[0], "#2");
    }
}
