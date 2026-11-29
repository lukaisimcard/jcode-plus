//! Minimal collapsible left studio sidebar: workspaces, recent jcode sessions,
//! and quick views.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use crate::display::{OverlayRect, OverlayTextLine};
use crate::workspace::info_pane::InfoKind;
use crate::workspace::layout::PaneRect;
use crate::workspace::theme::StudioPalette;

#[derive(Clone, Debug)]
pub struct RecentSessionItem {
    pub id: String,
    pub label: String,
    pub updated_secs: u64,
}

#[derive(Clone, Debug)]
pub struct SidebarTabItem<'a> {
    pub index: usize,
    pub title: &'a str,
    pub active: bool,
    pub has_unread: bool,
    pub pane_count: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarHit {
    NewSession,
    SelectTab(usize),
    ResumeSession(String),
    OpenView(InfoKind),
    SplitRight,
    SplitDown,
    CycleTheme,
}

#[derive(Clone, Debug)]
struct HitZone {
    rect: PaneRect,
    hit: SidebarHit,
}

#[derive(Clone, Debug)]
pub struct SidebarLayout {
    pub bounds: PaneRect,
    zones: Vec<HitZone>,
    cached_sessions: Vec<RecentSessionItem>,
    last_scan: Instant,
}

impl Default for SidebarLayout {
    fn default() -> Self {
        Self {
            bounds: PaneRect::new(0.0, 0.0, 0.0, 0.0),
            zones: Vec::new(),
            cached_sessions: Vec::new(),
            last_scan: Instant::now() - Duration::from_secs(60),
        }
    }
}

impl SidebarLayout {
    pub fn hit_test(&self, px: f32, py: f32) -> Option<SidebarHit> {
        self.zones.iter().find(|z| z.rect.contains(px, py)).map(|z| z.hit.clone())
    }

    pub fn refresh_sessions_if_stale(&mut self, jcode_home: Option<&PathBuf>) {
        if self.last_scan.elapsed() < Duration::from_secs(6) {
            return;
        }
        self.last_scan = Instant::now();
        self.cached_sessions = scan_recent_sessions(jcode_home);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn build(
        &mut self,
        area: PaneRect,
        cell_w: f32,
        cell_h: f32,
        tabs: &[SidebarTabItem<'_>],
        theme_name: &str,
        jcode_home: Option<&PathBuf>,
        pal: &StudioPalette,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) {
        self.bounds = area;
        self.zones.clear();
        self.refresh_sessions_if_stale(jcode_home);

        if area.width < 80.0 || area.height < 80.0 {
            return;
        }

        let ax = area.x.round();
        let ay = area.y.round();
        let aw = area.width.round();
        let ah = area.height.round();

        // Sidebar panel background + 1px right hairline border.
        rects.push(OverlayRect {
            x: ax,
            y: ay,
            width: aw - 1.0,
            height: ah,
            color: pal.sidebar_bg,
            alpha: 1.0,
        });
        rects.push(OverlayRect {
            x: ax + aw - 1.0,
            y: ay,
            width: 1.0,
            height: ah,
            color: pal.border,
            alpha: 1.0,
        });

        let pad_x = (ax + 10.0).round();
        let inner_w = (aw - 21.0).max(40.0);
        let max_chars = ((inner_w - 14.0) / cell_w).floor().max(4.0) as usize;
        let row_h = (cell_h + 6.0).round().max(20.0);
        let mut cur_y = (ay + 10.0).round();
        let limit_y = (ay + ah - row_h - 12.0).round();

        // Primary CTA button: `+ New Thread`
        let cta_h = (cell_h + 8.0).round().max(24.0);
        if cur_y + cta_h < limit_y {
            let cta_rect = PaneRect::new(pad_x, cur_y, inner_w, cta_h);
            rects.push(OverlayRect {
                x: cta_rect.x,
                y: cta_rect.y,
                width: cta_rect.width,
                height: cta_rect.height,
                color: pal.border_focus,
                alpha: 1.0,
            });
            rects.push(OverlayRect {
                x: cta_rect.x + 1.0,
                y: cta_rect.y + 1.0,
                width: (cta_rect.width - 2.0).max(1.0),
                height: (cta_rect.height - 2.0).max(1.0),
                color: pal.pill_active_bg,
                alpha: 1.0,
            });
            let label: String = "+ New Thread".chars().take(max_chars).collect();
            text.push(OverlayTextLine {
                x: (cta_rect.x + 8.0).round(),
                y: (cur_y + (cta_h - cell_h) * 0.5).round().max(cur_y + 1.0),
                text: label,
                fg: pal.text_primary,
                bg: pal.pill_active_bg,
            });
            self.zones.push(HitZone { rect: cta_rect, hit: SidebarHit::NewSession });
            cur_y += cta_h + 14.0;
        }

        // Section 1: WORKSPACES
        if cur_y + cell_h + 4.0 < limit_y {
            text.push(OverlayTextLine {
                x: pad_x,
                y: cur_y,
                text: "THREADS".chars().take(max_chars).collect(),
                fg: pal.text_muted,
                bg: pal.sidebar_bg,
            });
            cur_y += (cell_h + 6.0).round();

            for tab in tabs.iter().take(6) {
                if cur_y + row_h >= limit_y {
                    break;
                }
                let r = PaneRect::new(pad_x, cur_y, inner_w, row_h);
                let bg = if tab.active { pal.pill_active_bg } else { pal.sidebar_bg };
                if tab.active {
                    rects.push(OverlayRect {
                        x: r.x,
                        y: r.y,
                        width: r.width,
                        height: r.height,
                        color: bg,
                        alpha: 1.0,
                    });
                    rects.push(OverlayRect {
                        x: r.x,
                        y: r.y + 3.0,
                        width: 2.0,
                        height: (r.height - 6.0).max(1.0),
                        color: pal.accent,
                        alpha: 1.0,
                    });
                }
                let dot = if tab.has_unread {
                    "*"
                } else if tab.active {
                    ">"
                } else {
                    "-"
                };
                let split_suffix = if tab.pane_count > 1 {
                    format!(" [{}]", tab.pane_count)
                } else {
                    String::new()
                };
                let raw = format!("{dot} {}{}", tab.title, split_suffix);
                let line: String = raw.chars().take(max_chars).collect();
                text.push(OverlayTextLine {
                    x: (r.x + 8.0).round(),
                    y: (cur_y + (row_h - cell_h) * 0.5).round().max(cur_y + 1.0),
                    text: line,
                    fg: if tab.active { pal.text_primary } else { pal.text_muted },
                    bg,
                });
                self.zones.push(HitZone { rect: r, hit: SidebarHit::SelectTab(tab.index) });
                cur_y += row_h + 2.0;
            }
            cur_y += 10.0;
        }

        // Section 2: RECENT SESSIONS (live from ~/.jcode/sessions/)
        if !self.cached_sessions.is_empty() && cur_y + cell_h + row_h < limit_y {
            text.push(OverlayTextLine {
                x: pad_x,
                y: cur_y,
                text: "RECENT".chars().take(max_chars).collect(),
                fg: pal.text_muted,
                bg: pal.sidebar_bg,
            });
            cur_y += (cell_h + 6.0).round();

            for sess in self.cached_sessions.iter().take(6) {
                if cur_y + row_h >= limit_y {
                    break;
                }
                let r = PaneRect::new(pad_x, cur_y, inner_w, row_h);
                let line: String = format!("  {}", sess.label).chars().take(max_chars).collect();
                text.push(OverlayTextLine {
                    x: (r.x + 2.0).round(),
                    y: (cur_y + (row_h - cell_h) * 0.5).round().max(cur_y + 1.0),
                    text: line,
                    fg: pal.text_muted,
                    bg: pal.sidebar_bg,
                });
                self.zones.push(HitZone {
                    rect: r,
                    hit: SidebarHit::ResumeSession(sess.id.clone()),
                });
                cur_y += row_h + 1.0;
            }
            cur_y += 10.0;
        }

        // Section 3: VIEWS (compact flat list)
        if cur_y + cell_h + 4.0 < limit_y {
            text.push(OverlayTextLine {
                x: pad_x,
                y: cur_y,
                text: "VIEWS".chars().take(max_chars).collect(),
                fg: pal.text_muted,
                bg: pal.sidebar_bg,
            });
            cur_y += (cell_h + 6.0).round();

            let views = [
                ("Sessions", InfoKind::Sessions),
                ("Tasks", InfoKind::Tasks),
                ("Images", InfoKind::Graphics),
                ("Settings", InfoKind::Customize),
            ];
            for (label, kind) in views {
                if cur_y + row_h >= limit_y {
                    break;
                }
                let r = PaneRect::new(pad_x, cur_y, inner_w, row_h);
                text.push(OverlayTextLine {
                    x: (r.x + 6.0).round(),
                    y: (cur_y + (row_h - cell_h) * 0.5).round().max(cur_y + 1.0),
                    text: label.chars().take(max_chars).collect(),
                    fg: pal.text_muted,
                    bg: pal.sidebar_bg,
                });
                self.zones.push(HitZone { rect: r, hit: SidebarHit::OpenView(kind) });
                cur_y += row_h + 1.0;
            }
        }

        // Bottom theme selector line pinned cleanly at footer of sidebar
        let footer_r = PaneRect::new(pad_x, (ay + ah - row_h - 6.0).round(), inner_w, row_h);
        rects.push(OverlayRect {
            x: footer_r.x,
            y: footer_r.y,
            width: footer_r.width,
            height: 1.0,
            color: pal.border,
            alpha: 1.0,
        });
        let theme_lbl: String = format!("Theme: {theme_name}").chars().take(max_chars).collect();
        text.push(OverlayTextLine {
            x: (footer_r.x + 4.0).round(),
            y: (footer_r.y + (row_h - cell_h) * 0.5).round().max(footer_r.y + 2.0),
            text: theme_lbl,
            fg: pal.text_muted,
            bg: pal.sidebar_bg,
        });
        self.zones.push(HitZone { rect: footer_r, hit: SidebarHit::CycleTheme });
    }
}

fn scan_recent_sessions(jcode_home: Option<&PathBuf>) -> Vec<RecentSessionItem> {
    let base = jcode_home
        .cloned()
        .or_else(|| home::home_dir().map(|h| h.join(".jcode")))
        .unwrap_or_else(|| PathBuf::from(".jcode"));
    let sessions_dir = base.join("sessions");
    let Ok(entries) = fs::read_dir(sessions_dir) else {
        return Vec::new();
    };
    // Sort by mtime first and only read the newest 10 files so sidebar stays instant.
    let mut files: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                return None;
            }
            let secs = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            Some((secs, path))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files.truncate(10);

    let mut items = Vec::with_capacity(files.len());
    for (updated_secs, path) in files {
        let Ok(raw) = fs::read_to_string(&path) else { continue };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else { continue };
        let id = v
            .get("id")
            .and_then(|s| s.as_str())
            .map(str::to_string)
            .unwrap_or_else(|| {
                path.file_stem().and_then(|s| s.to_str()).unwrap_or("session").to_string()
            });
        let title = v
            .get("title")
            .or_else(|| v.get("short_name"))
            .and_then(|s| s.as_str())
            .unwrap_or(&id)
            .replace('\n', " ");
        items.push(RecentSessionItem { id, label: title, updated_secs });
    }
    items
}
