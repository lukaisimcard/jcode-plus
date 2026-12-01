//! Sortable information & customization pane views (Sessions, Tasks, Graphics, Customize, Diagnostics).

use std::cmp::Ordering;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::display::{OverlayRect, OverlayTextLine};
use crate::workspace::icons::{self, Icon};
use crate::workspace::layout::PaneRect;
use crate::workspace::theme::{StudioPalette, StudioProfile};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InfoKind {
    Sessions,
    Tasks,
    Graphics,
    Customize,
    Diagnostics,
    /// Keyboard Shortcuts (drawn and driven by `shortcuts_ui`, no table rows).
    Shortcuts,
    /// Token usage + optimizer (rows built by `ext_views`).
    Tokens,
    /// Skills manager (rows built by `ext_views`).
    Skills,
    /// MCP servers + plugin bundles (rows built by `ext_views`).
    Plugins,
    /// Theme Studio: gallery + editor (drawn and driven by `theme_editor`, no table rows).
    Themes,
}

impl InfoKind {
    pub fn title(self) -> &'static str {
        match self {
            Self::Sessions => "Sessions",
            Self::Tasks => "Tasks",
            Self::Graphics => "Images",
            Self::Customize => "Settings",
            Self::Diagnostics => "Diagnostics",
            Self::Shortcuts => "Keyboard Shortcuts",
            Self::Tokens => "Tokens",
            Self::Skills => "Skills",
            Self::Plugins => "Plugins",
            Self::Themes => "Theme Studio",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Sessions => Self::Tasks,
            Self::Tasks => Self::Graphics,
            Self::Graphics => Self::Customize,
            Self::Customize => Self::Diagnostics,
            Self::Diagnostics => Self::Tokens,
            Self::Tokens => Self::Skills,
            Self::Skills => Self::Plugins,
            Self::Plugins | Self::Shortcuts | Self::Themes => Self::Sessions,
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
    pub active_images: Vec<(u32, u32, u32, usize, usize)>,
    pub jcode_home: Option<PathBuf>,
    pub profile: StudioProfile,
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
    /// `ExtRows::generation` last copied into `rows` (Tokens / Skills / Plugins).
    pub ext_gen: u64,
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
            ext_gen: 0,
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
        self.ext_gen = 0;
        self.configure_columns();
        self.refresh(ctx);
    }

    fn configure_columns(&mut self) {
        match self.kind {
            InfoKind::Sessions => {
                self.columns = vec!["Thread", "Project", "Model", "Msgs", "Updated"];
                self.col_widths = vec![36, 14, 18, 6, 10];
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
            InfoKind::Customize => {
                self.columns = vec!["Setting", "Value", "Click / Enter for the next option"];
                self.col_widths = vec![27, 24, 42];
                self.sort_col = 0;
                self.sort_order = SortOrder::Asc;
            },
            InfoKind::Diagnostics => {
                self.columns = vec!["Metric", "Value", "Detail"];
                self.col_widths = vec![22, 18, 40];
                self.sort_col = 0;
                self.sort_order = SortOrder::Asc;
            },
            InfoKind::Shortcuts | InfoKind::Themes => {
                self.columns = Vec::new();
                self.col_widths = Vec::new();
            },
            InfoKind::Tokens | InfoKind::Skills | InfoKind::Plugins => {
                (self.columns, self.col_widths) = crate::workspace::ext_views::columns(self.kind);
                self.sort_col = 0;
                self.sort_order = SortOrder::Asc;
            },
        }
    }

    /// Copy rows built by `ext_views` when they changed (cheap no-op otherwise).
    pub fn sync_ext(&mut self, rows: &crate::workspace::ext_views::ExtRows) {
        if self.ext_gen == rows.generation {
            return;
        }
        self.ext_gen = rows.generation;
        self.rows = rows.rows(self.kind).to_vec();
        self.status_hint = rows.status.clone();
        self.apply_sort();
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
        if self.kind == InfoKind::Customize || crate::workspace::ext_views::is_ext(self.kind) {
            if self.selected >= self.rows.len() {
                self.selected = self.rows.len().saturating_sub(1);
            }
            return;
        }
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
        if crate::workspace::ext_views::is_ext(self.kind) {
            // Rows come from `sync_ext`.
            return;
        }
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
            InfoKind::Customize => {
                let p = &ctx.profile;
                let items = [
                    ("Theme Preset", p.theme_label().to_string(), "Cycle T3 Code / Onyx Black / T3 Obsidian / Midnight / Emerald / Ember / Daylight", "custom:theme"),
                    ("UI Style", p.ui_style.label().to_string(), "Soft: calmer, lower-contrast chrome. Classic: the original look", "custom:ui_style"),
                    ("Terminal Look", p.terminal_look.label().to_string(), "Soft: gentler text and colors, more line spacing and padding. Classic: the original terminal", "custom:terminal_look"),
                    ("jcode View", p.jcode_view.label().to_string(), "Harness: T3-style chat view with a composer. Terminal: the plain jcode TUI. Ctrl+Shift+H switches one pane", "custom:jcode_view"),
                    ("Theme Studio", format!("{} themes", crate::workspace::theme_custom::entries().len()), "Browse, create, edit, import and share custom themes", "custom:theme_studio"),
                    ("Accent Color", p.accent.label().to_string(), "Cycle accent highlight (Theme / Indigo / Cyan / Mint / Amber / Rose / Violet / Pink)", "custom:accent"),
                    ("Terminal Zoom (+)", format!("{:.2} pt", p.terminal_pt()), "Ctrl +/- / Ctrl+0 to reset. Zooms terminal panes only, not the UI", "custom:font_up"),
                    ("Terminal Zoom (-)", format!("{:.2} pt", p.terminal_pt()), "Ctrl +/- / Ctrl+0 to reset. Ctrl+wheel over a pane also zooms", "custom:font_down"),
                    ("Terminal Zoom Reset", format!("{:.2} pt", super::theme::StudioProfile::default().font_size_px), "Ctrl+0: back to the default terminal font size", "custom:font_reset"),
                    ("UI Scale", format!("{:.0}%", p.ui_scale() * 100.0), "Cycle chrome size (80% / 90% / 100% / 110% / 125% / 150%). Terminal unchanged", "custom:ui_scale"),
                    ("Left Sidebar", on_off(p.show_sidebar).to_string(), "Show/hide the T3-style session & view navigation rail", "custom:sidebar"),
                    ("Top Header Bar", on_off(p.show_top_bar).to_string(), "Show/hide the top workspace tab & action bar", "custom:topbar"),
                    ("Bottom Status Bar", on_off(p.show_status_bar).to_string(), "Show/hide the bottom customizer & status strip", "custom:statusbar"),
                    ("Pane Headers", on_off(p.show_pane_headers).to_string(), "Show/hide per-pane studio card title bars", "custom:headers"),
                    ("Window Opacity", format!("{:.0}%", p.opacity * 100.0), "Cycle opacity (100% / 95% / 90% / 85%)", "custom:opacity"),
                    ("Mouse Capture", if ctx.alt_scroll_locked { "Off (select text)" } else { "On (app gets mouse)" }.to_string(), "Off: click-drag selects text natively; the wheel still scrolls jcode", "custom:wheel"),
                    ("Icons", p.icons.label().to_string(), "Cycle chrome icons (Emoji / Symbols / Off)", "custom:icons"),
                    ("jcode Emoji", on_off(icons::jcode_emoji()).to_string(), "jcode [display] emoji (backs up config.toml, applies to new threads)", "custom:jcode_emoji"),
                    ("Keyboard Shortcuts", format!("{} custom", p.keybinds.len()), "View and change shortcuts (Ctrl+/ shows a cheat sheet)", "custom:shortcuts"),
                    ("Save Studio Config", "studio.toml".to_string(), "Persist theme, font, and layout settings to disk", "custom:save"),
                    ("Restore Workspace on Launch", on_off(p.restore_workspace).to_string(), "Reopen saved windows, tabs, splits and threads at startup", "custom:restore_toggle"),
                    ("Save Workspace Now", "workspace.json".to_string(), "Save all windows, tabs, splits and thread ids (autosaves too)", "custom:save_workspace"),
                    ("Restore Last Workspace", "workspace.json".to_string(), "Reopen saved windows whose threads are not open", "custom:restore_workspace"),
                    ("Automatic Updates", on_off(p.auto_update).to_string(), "Download new jcode+ releases in the background and install them when jcode+ quits", "update:auto"),
                    ("Check for Updates", crate::updater::status_label(), "Click to check now. A ready update installs on Restart (workspace is restored)", "update:check"),
                ];
                for (setting, value, desc, action) in items {
                    self.rows.push(InfoRow {
                        cells: vec![setting.to_string(), value, desc.to_string()],
                        sort_keys: vec![],
                        payload: Some(action.to_string()),
                    });
                }
                // Voice prompting (Ctrl+Alt+D). Listing microphones also warms the cache.
                #[cfg(not(test))]
                let _ = crate::workspace::dictation::microphones();
                let v = &p.voice;
                let voice = [
                    ("Voice Microphone", v.mic_label().to_string(), "Click to cycle input devices. Used only while dictating, then the Windows default is restored", "voice:mic"),
                    ("Voice Rescan Mics", "Rescan".to_string(), "Re-scan input devices after plugging one in", "voice:mic_refresh"),
                    ("Voice Engine", v.engine.label().to_string(), "Whisper: local and most accurate, transcribes when you stop (190 MB download on first use)", "voice:engine"),
                    ("Voice Language", v.language_label().to_string(), "Windows engines only (Whisper is English)", "voice:language"),
                    ("Voice Pause", format!("{:.1} s", v.pause_ms as f32 / 1000.0), "Windows engines: silence that ends a phrase", "voice:pause"),
                    ("Voice Auto-send", on_off(v.auto_send).to_string(), "Press Enter for you when you stop dictating", "voice:auto_send"),
                    ("Windows Sound", "Open".to_string(), "Windows sound settings: test mic levels or set the default input", "voice:win_sound"),
                    ("Windows Speech", "Open".to_string(), "Turn on Online speech recognition for the Windows engine", "voice:win_speech"),
                ];
                for (setting, value, desc, action) in voice {
                    self.rows.push(InfoRow {
                        cells: vec![setting.to_string(), value, desc.to_string()],
                        sort_keys: vec![],
                        payload: Some(action.to_string()),
                    });
                }
            },
            InfoKind::Diagnostics => {
                let items = [
                    ("Application", "jcode+ Studio".to_string(), "Standalone GPU workspace (Kitty graphics + OSC 9/99)".to_string()),
                    ("Active Theme", ctx.profile.theme_label().to_string(), format!("Accent: {} | Terminal: {:.1}pt | UI: {:.0}%", ctx.profile.accent.label(), ctx.profile.terminal_pt(), ctx.profile.ui_scale() * 100.0)),
                    ("Workspaces Open", ctx.open_tabs.to_string(), "Ctrl+Shift+T new, Ctrl+Shift+D detach".to_string()),
                    ("Panes Open", ctx.open_panes.to_string(), "Ctrl+Shift+\\ or - to split".to_string()),
                    (
                        "Mouse Capture",
                        if ctx.alt_scroll_locked { "Off (select text)" } else { "On (app gets mouse)" }.to_string(),
                        "Alt+Shift+S or the status bar Mouse pill toggles; wheel always scrolls jcode".to_string(),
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
            InfoKind::Shortcuts | InfoKind::Tokens | InfoKind::Skills | InfoKind::Plugins | InfoKind::Themes => {},
        }
        self.apply_sort();
    }

    fn load_sessions(&mut self, _ctx: &InfoContextSnapshot) {
        // Cached head/tail thread index (no file IO on the UI thread).
        let threads = crate::workspace::threads::index();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        for t in threads.iter().take(200) {
            let project = t
                .working_dir
                .as_deref()
                .map(crate::workspace::projects::folder_name)
                .unwrap_or_else(|| "-".into());
            let model = t.model.clone().unwrap_or_else(|| "-".into());
            let msgs = t.msg_estimate as i64;
            let age = format_age_secs(now.saturating_sub(t.updated));
            self.rows.push(InfoRow {
                cells: vec![t.summary.clone(), project.clone(), model.clone(), format!("~{msgs}"), age],
                sort_keys: vec![
                    SortKey::Text(t.summary.clone()),
                    SortKey::Text(project),
                    SortKey::Text(model),
                    SortKey::Number(msgs),
                    SortKey::Number(t.updated as i64),
                ],
                payload: Some(format!("resume:{}", t.id)),
            });
        }
        if self.rows.is_empty() {
            self.status_hint = "Scanning threads".into();
        } else if self.status_hint == "Scanning threads" {
            self.status_hint.clear();
        }
    }

    fn load_tasks(&mut self, ctx: &InfoContextSnapshot) {
        let Some(dir) = sessions_dir(ctx) else { return };
        let (tasks, loaded) = task_rows(dir);
        if !loaded {
            self.status_hint = "Loading tasks".into();
        } else if self.status_hint == "Loading tasks" {
            self.status_hint.clear();
        }
        for [session, status, priority, name] in tasks.iter().cloned() {
            {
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

    /// Handle click inside pane; returns an optional action payload when a row is activated.
    pub fn handle_click(&mut self, px: f32, py: f32, rect: PaneRect, cell_w: f32, cell_h: f32) -> Option<String> {
        if !rect.contains(px, py) || cell_h <= 0.0 || cell_w <= 0.0 {
            return None;
        }
        let rel_row = ((py - rect.y) / cell_h).floor() as usize;
        let rel_col = ((px - rect.x) / cell_w).floor() as usize;

        if rel_row == 1 {
            let mut cursor = 1usize;
            for (idx, &w) in self.col_widths.iter().enumerate() {
                if rel_col >= cursor && rel_col < cursor + w + 2 {
                    self.sort_by(idx);
                    return None;
                }
                cursor += w + 2;
            }
            return None;
        }

        if rel_row >= 2 {
            let row_idx = self.scroll_offset + (rel_row - 2);
            let indices = self.filtered_indices();
            if let Some(&actual_idx) = indices.get(row_idx) {
                self.selected = row_idx;
                return self.rows.get(actual_idx).and_then(|r| r.payload.clone());
            }
        }
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_overlay(
        &mut self,
        rect: PaneRect,
        cell_w: f32,
        cell_h: f32,
        focused: bool,
        pal: &StudioPalette,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) {
        let bg = pal.pane_bg;
        let fg = pal.text_primary;
        let accent = if focused { pal.accent } else { pal.text_muted };
        let header_bg = pal.pane_bg;
        let sel_bg = pal.pill_active_bg;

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

        // Row 0: view title (primary) + faint key hints.
        let sort_name = self.columns.get(self.sort_col).copied().unwrap_or("-");
        let ext = crate::workspace::ext_views::is_ext(self.kind);
        let title = if self.kind == InfoKind::Customize { "Settings" } else { self.kind.title() };
        let hints = if ext {
            crate::workspace::ext_views::hints(self.kind).to_string()
        } else if self.kind == InfoKind::Customize {
            "Click or Enter to cycle through the options  \u{00b7}  k switch view".to_string()
        } else if self.kind == InfoKind::Graphics {
            "Enter copies the image  \u{00b7}  Alt+O opens it in the viewer  \u{00b7}  k view".to_string()
        } else {
            format!(
                "Sorted by {} {}  \u{00b7}  k view  s column  r order  Enter open",
                sort_name,
                self.sort_order.arrow()
            )
        };
        let hints = if self.status_hint.is_empty() {
            hints
        } else {
            format!("{}  \u{00b7}  {hints}", self.status_hint)
        };
        let title = icons::labeled(icons::info_icon(self.kind).prefix(), title, max_cols.saturating_sub(1));
        let title_chars = icons::cells(&title) + 1;
        text.push(OverlayTextLine {
            x: rect.x,
            y: rect.y,
            text: format!(" {title}"),
            fg: if focused { fg } else { pal.text_muted },
            bg: header_bg,
        });
        if max_cols > title_chars + 4 {
            text.push(OverlayTextLine {
                x: rect.x + ((title_chars + 3) as f32 * cell_w).round(),
                y: rect.y,
                text: truncate_chars(&hints, max_cols - title_chars - 3),
                fg: pal.text_faint(),
                bg: header_bg,
            });
        }

        // Row 1: column headers, muted, with a hairline beneath.
        let col_header_bg = bg;
        rects.push(OverlayRect {
            x: rect.x,
            y: rect.y + 2.0 * cell_h - 1.0,
            width: rect.width,
            height: 1.0,
            color: pal.border,
            alpha: 1.0,
        });
        let mut header_str = String::from(" ");
        for (i, &col) in self.columns.iter().enumerate() {
            let w = self.col_widths.get(i).copied().unwrap_or(16);
            let label = if self.kind != InfoKind::Customize && !ext && i == self.sort_col {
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
            fg: pal.text_muted,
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
                crate::workspace::chrome::rounded_rect(
                    rects,
                    PaneRect::new(rect.x, y, rect.width, cell_h),
                    row_bg,
                );
                rects.push(OverlayRect {
                    x: rect.x,
                    y: y + 3.0,
                    width: 2.0,
                    height: (cell_h - 6.0).max(1.0),
                    color: accent,
                    alpha: 1.0,
                });
            }
            let mut line = String::from("  ");
            // Section header rows (ext views): first cell only, spanning the full width.
            let spans = row.payload.is_none()
                && row.cells.len() > 1
                && row.cells[1..].iter().all(String::is_empty)
                && crate::workspace::ext_views::is_ext(self.kind);
            for (i, cell) in row.cells.iter().enumerate() {
                if spans {
                    line.push_str(cell);
                    break;
                }
                let w = self.col_widths.get(i).copied().unwrap_or(16);
                // The last column takes whatever width is left (clipped to the pane below).
                let last = i + 1 == row.cells.len();
                match self.cell_icon(row, i) {
                    Some(icon) if last => line.push_str(&icons::labeled(icon, cell, w)),
                    Some(icon) => line.push_str(&pad_clip(&icons::labeled(icon, cell, w), w)),
                    None if last => line.push_str(cell),
                    None => line.push_str(&pad_clip(cell, w)),
                }
                line.push_str("  ");
            }
            text.push(OverlayTextLine {
                x: rect.x,
                y,
                text: icons::clip_cells(&line, max_cols),
                fg: if is_sel { fg } else { pal.text_primary * 0.85 + pal.pane_bg * 0.15 },
                bg: row_bg,
            });
        }
    }

    /// Decorative icon drawn before a cell (render only, so filtering and copy see plain text).
    fn cell_icon(&self, row: &InfoRow, col: usize) -> Option<&'static str> {
        let icon = match (self.kind, col) {
            (InfoKind::Tasks, 1) => match row.cells.get(1).map(String::as_str) {
                Some("completed" | "done") => Icon::Success,
                Some("in_progress" | "running") => Icon::Running,
                Some("blocked" | "failed") => Icon::Warning,
                _ => return None,
            },
            (InfoKind::Sessions, 0) => Icon::Thread,
            (InfoKind::Customize, 0) => match row.payload.as_deref()? {
                "custom:theme" | "custom:accent" | "custom:theme_studio" | "custom:ui_style" | "custom:terminal_look" | "custom:jcode_view" => Icon::Theme,
                "custom:sidebar" | "custom:topbar" | "custom:statusbar" | "custom:headers" => Icon::Views,
                "custom:icons" => Icon::Skills,
                "custom:save" => Icon::Save,
                "custom:shortcuts" => Icon::Shortcuts,
                _ => return None,
            },
            _ => return None,
        };
        Some(icon.prefix()).filter(|s| !s.is_empty())
    }
}

fn on_off(v: bool) -> &'static str {
    if v { "On" } else { "Off" }
}

type TaskRow = [String; 4];

#[derive(Default)]
struct TaskCache {
    dir: Option<PathBuf>,
    rows: std::sync::Arc<Vec<TaskRow>>,
    loaded: bool,
    in_flight: bool,
    /// Parsed todos per session file, keyed by path, reused while its mtime is unchanged.
    files: std::collections::HashMap<PathBuf, (SystemTime, Vec<TaskRow>)>,
}

static TASKS: std::sync::Mutex<Option<TaskCache>> = std::sync::Mutex::new(None);

/// Todos of the 15 newest jcode sessions in `dir`: the last result immediately, plus a
/// background refresh (only changed files are parsed again). `false` until the first load.
fn task_rows(dir: PathBuf) -> (std::sync::Arc<Vec<TaskRow>>, bool) {
    let mut guard = TASKS.lock().unwrap_or_else(|e| e.into_inner());
    let cache = guard.get_or_insert_with(TaskCache::default);
    if cache.dir.as_ref() != Some(&dir) {
        *cache = TaskCache { dir: Some(dir.clone()), ..Default::default() };
    }
    let out = (cache.rows.clone(), cache.loaded);
    if !cache.in_flight {
        cache.in_flight = true;
        let previous = std::mem::take(&mut cache.files);
        drop(guard);
        let spawned = std::thread::Builder::new().name("jcode-plus-tasks".into()).spawn(move || {
            let (rows, files) = scan_tasks(&dir, previous);
            let mut guard = TASKS.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cache) = guard.as_mut().filter(|c| c.dir.as_ref() == Some(&dir)) {
                cache.rows = std::sync::Arc::new(rows);
                cache.files = files;
                cache.loaded = true;
                cache.in_flight = false;
            }
        });
        if spawned.is_err() {
            if let Some(cache) = TASKS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                cache.in_flight = false;
            }
        }
    }
    out
}

fn scan_tasks(
    dir: &std::path::Path,
    mut previous: std::collections::HashMap<PathBuf, (SystemTime, Vec<TaskRow>)>,
) -> (Vec<TaskRow>, std::collections::HashMap<PathBuf, (SystemTime, Vec<TaskRow>)>) {
    let mut files: Vec<(SystemTime, PathBuf)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
        .filter_map(|p| Some((p.metadata().ok()?.modified().ok()?, p)))
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files.truncate(15);

    let mut rows = Vec::new();
    let mut kept = std::collections::HashMap::new();
    for (mtime, path) in files {
        let parsed = match previous.remove(&path) {
            Some((t, r)) if t == mtime => r,
            _ => parse_task_file(&path),
        };
        rows.extend(parsed.iter().cloned());
        kept.insert(path, (mtime, parsed));
    }
    (rows, kept)
}

fn parse_task_file(path: &std::path::Path) -> Vec<TaskRow> {
    let Ok(raw) = fs::read_to_string(path) else { return Vec::new() };
    let Ok(json) = serde_json::from_str::<Value>(&raw) else { return Vec::new() };
    let session = json.get("short_name").and_then(|v| v.as_str()).unwrap_or("-").to_string();
    let Some(todos) = json.get("todos").and_then(|v| v.as_array()) else { return Vec::new() };
    let field = |t: &Value, key: &str, default: &str| {
        t.get(key).and_then(|v| v.as_str()).unwrap_or(default).to_string()
    };
    todos
        .iter()
        .map(|t| {
            [
                session.clone(),
                field(t, "status", "pending"),
                field(t, "priority", "normal"),
                field(t, "name", "-"),
            ]
        })
        .collect()
}

fn sessions_dir(ctx: &InfoContextSnapshot) -> Option<PathBuf> {
    if let Some(home) = &ctx.jcode_home {
        return Some(home.join("sessions"));
    }
    home::home_dir().map(|h| h.join(".jcode").join("sessions"))
}

fn format_age_secs(secs: u64) -> String {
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
    // Cell-aware so wide icons never shift the following columns.
    let mut out = String::new();
    let mut len = 0;
    for c in s.chars() {
        let w = icons::cells(c.encode_utf8(&mut [0; 4]));
        if len + w > width {
            break;
        }
        len += w;
        out.push(c);
    }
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
                sort_keys: vec![
                    SortKey::Number(2),
                    SortKey::Number(40000),
                    SortKey::Number(16),
                    SortKey::Text("Kitty".into()),
                ],
                payload: None,
            },
            InfoRow {
                cells: vec!["#1".into(), "100x100".into(), "2x2".into(), "Kitty".into()],
                sort_keys: vec![
                    SortKey::Number(1),
                    SortKey::Number(10000),
                    SortKey::Number(4),
                    SortKey::Text("Kitty".into()),
                ],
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
