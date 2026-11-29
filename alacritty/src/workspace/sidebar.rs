//! Minimal collapsible left studio sidebar: workspaces, recent jcode sessions,
//! and quick views.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use alacritty_terminal::event::Event as TerminalEvent;

use crate::display::{OverlayRect, OverlayTextLine};
use crate::event::{EventProxy, EventType};
use crate::workspace::info_pane::InfoKind;
use crate::workspace::layout::PaneRect;
use crate::workspace::projects::{self, ProjectHit, ProjectsView, SectionMetrics};
use crate::workspace::theme::StudioPalette;

#[derive(Clone, Debug)]
pub struct RecentSessionItem {
    pub id: String,
    pub label: String,
    pub updated_secs: u64,
    pub working_dir: Option<PathBuf>,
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
    Project(ProjectHit),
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
    /// Background session scan result slot (scans never run on the UI thread).
    scan_slot: Option<Arc<Mutex<Option<Vec<RecentSessionItem>>>>>,
    /// Window wake handle for background results (set by `sync_projects_view`).
    pub wake: Option<EventProxy>,
    /// `(id, label)` of RECENT rows for the active project, rebuilt only on change.
    recent_rows: Vec<(String, String)>,
    recent_dirty: bool,
    /// PROJECTS section snapshot, set by `Workspace::sync_projects_view` each frame.
    pub projects: Option<ProjectsView>,
    /// Active project: RECENT only lists sessions that ran in this folder.
    project_filter: Option<PathBuf>,
}

impl Default for SidebarLayout {
    fn default() -> Self {
        Self {
            bounds: PaneRect::new(0.0, 0.0, 0.0, 0.0),
            zones: Vec::new(),
            cached_sessions: Vec::new(),
            last_scan: Instant::now() - Duration::from_secs(60),
            scan_slot: None,
            wake: None,
            recent_rows: Vec::new(),
            recent_dirty: true,
            projects: None,
            project_filter: None,
        }
    }
}

impl SidebarLayout {
    pub fn hit_test(&self, px: f32, py: f32) -> Option<SidebarHit> {
        self.zones.iter().find(|z| z.rect.contains(px, py)).map(|z| z.hit.clone())
    }

    pub fn refresh_sessions_if_stale(&mut self, jcode_home: Option<&PathBuf>) {
        if let Some(slot) = &self.scan_slot {
            if let Some(items) = slot.lock().ok().and_then(|mut s| s.take()) {
                self.cached_sessions = items;
                self.scan_slot = None;
                self.recent_dirty = true;
            }
            return;
        }
        if self.last_scan.elapsed() < Duration::from_secs(6) {
            return;
        }
        self.last_scan = Instant::now();
        let slot = Arc::new(Mutex::new(None));
        let out = slot.clone();
        let home = jcode_home.cloned();
        let wake = self.wake.clone();
        let spawned = std::thread::Builder::new().name("jcode-session-scan".into()).spawn(move || {
            let items = scan_recent_sessions(home.as_ref());
            if let Ok(mut s) = out.lock() {
                *s = Some(items);
            }
            if let Some(w) = wake {
                w.send_event(EventType::Terminal(TerminalEvent::Wakeup));
            }
        });
        if spawned.is_ok() {
            self.scan_slot = Some(slot);
        }
    }

    /// Group RECENT sessions under the active project folder.
    pub fn set_project_filter(&mut self, dir: Option<PathBuf>) {
        self.project_filter = dir;
        self.recent_dirty = true;
    }

    fn rebuild_recent_if_dirty(&mut self) {
        if !std::mem::take(&mut self.recent_dirty) {
            return;
        }
        let filter = self.project_filter.as_ref().map(|f| projects::path_key(f));
        self.recent_rows.clear();
        self.recent_rows.extend(
            self.cached_sessions
                .iter()
                .filter(|s| match (&filter, &s.working_dir) {
                    (Some(f), Some(w)) => projects::path_key(w) == *f,
                    (Some(_), None) => false,
                    (None, _) => true,
                })
                .take(6)
                .map(|s| (s.id.clone(), format!("  {}", s.label))),
        );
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

        // Section 0: PROJECTS (owned by workspace/projects.rs).
        if let Some(view) = self.projects.take() {
            let metrics =
                SectionMetrics { pad_x, inner_w, row_h, cell_w, cell_h, limit_y };
            let mut zones = Vec::new();
            cur_y = projects::build_section(&view, &metrics, cur_y, pal, rects, text, &mut zones);
            self.zones.extend(zones.into_iter().map(|(rect, hit)| HitZone { rect, hit }));
            self.projects = Some(view);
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
        self.rebuild_recent_if_dirty();
        if !self.recent_rows.is_empty() && cur_y + cell_h + row_h < limit_y {
            text.push(OverlayTextLine {
                x: pad_x,
                y: cur_y,
                text: "RECENT".chars().take(max_chars).collect(),
                fg: pal.text_muted,
                bg: pal.sidebar_bg,
            });
            cur_y += (cell_h + 6.0).round();

            for (id, label) in &self.recent_rows {
                if cur_y + row_h >= limit_y {
                    break;
                }
                let r = PaneRect::new(pad_x, cur_y, inner_w, row_h);
                let line: String = label.chars().take(max_chars).collect();
                text.push(OverlayTextLine {
                    x: (r.x + 2.0).round(),
                    y: (cur_y + (row_h - cell_h) * 0.5).round().max(cur_y + 1.0),
                    text: line,
                    fg: pal.text_muted,
                    bg: pal.sidebar_bg,
                });
                self.zones.push(HitZone {
                    rect: r,
                    hit: SidebarHit::ResumeSession(id.clone()),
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
    // Head/tail reads only (session files can be tens of MB). Read enough files to still fill
    // RECENT after grouping by the active project.
    let mut files = projects::session_files(jcode_home.map(PathBuf::as_path));
    files.truncate(60);
    files
        .into_iter()
        .filter_map(|(updated_secs, path)| {
            let meta = projects::read_session_meta(&path)?;
            let id = meta.id.unwrap_or_else(|| {
                path.file_stem().and_then(|s| s.to_str()).unwrap_or("session").to_string()
            });
            let label = meta.title.unwrap_or_else(|| id.clone()).replace('\n', " ");
            let working_dir = meta.working_dir.map(PathBuf::from);
            Some(RecentSessionItem { id, label, updated_secs, working_dir })
        })
        .collect()
}
