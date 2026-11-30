//! Sidebar ACTIVE section: every jcode pane in every jcode+ window with its project, a short
//! summary of what it is doing, and its turn state. Rows have a Stop (while working) or Resume
//! (after a stop) button, and clicking a row focuses that pane's tab (raising its window when
//! the pane lives in another, popped-out window). Other windows' rows are pushed in by the
//! event `Processor` (`Workspace::peer_agents`).
//!
//! Built once per frame from cached state only: the pane's title-derived busy state
//! (`stop_queue`), the thread index (`threads`) and launch folders (`session_store`). No IO.

use crate::display::color::Rgb;
use crate::display::{OverlayRect, OverlayTextLine};
use crate::workspace::chrome::{self, is_hover, text_px};
use crate::workspace::icons;
use crate::workspace::layout::{PaneId, PaneRect};
use crate::workspace::projects::{self, SectionMetrics};
use crate::workspace::sidebar::SidebarHit;
use crate::workspace::theme::StudioPalette;
use crate::workspace::{PaneKind, Workspace, agent_notify, threads};

/// Max agent rows drawn in the sidebar.
pub const MAX_ROWS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum AgentState {
    Working,
    Stopping,
    Stopped,
    Idle,
}

impl AgentState {
    fn rank(self) -> u8 {
        match self {
            Self::Working | Self::Stopping => 0,
            Self::Stopped => 1,
            Self::Idle => 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveAgent {
    pub pane: PaneId,
    /// Project folder name (or tab title when the folder is unknown).
    pub project: String,
    /// Short "what it's doing": the thread's summary title, else the pane title.
    pub summary: String,
    pub state: AgentState,
    /// jcode's elapsed hint while working (e.g. `~9s`).
    pub elapsed: String,
    pub queued: u32,
    /// The pane is the focused pane of the visible tab.
    pub focused: bool,
    /// The pane lives in another window (actions are routed through the `Processor`).
    pub remote: bool,
}

/// Action on an ACTIVE row whose pane lives in another window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentAction {
    Focus,
    Stop,
    Resume,
}

impl ActiveAgent {
    /// Status words shown after the summary.
    pub fn status(&self) -> String {
        let mut s = match self.state {
            AgentState::Working if self.elapsed.is_empty() => "Working".to_string(),
            AgentState::Working => format!("Working {}", self.elapsed),
            AgentState::Stopping => "Stopping".to_string(),
            AgentState::Stopped => "Stopped".to_string(),
            AgentState::Idle => "Idle".to_string(),
        };
        if self.queued > 0 {
            s.push_str(&format!(", {} queued", self.queued));
        }
        s
    }
}

impl Workspace {
    /// jcode panes of this window, working ones first (then stopped, then idle), in tab order.
    pub fn active_agents(&self) -> Vec<ActiveAgent> {
        let focused = self.active_pane_id();
        let mut out = Vec::new();
        let mut ids = Vec::new();
        for (ti, tab) in self.tabs.iter().enumerate() {
            ids.clear();
            tab.root.leaf_ids(&mut ids);
            for &id in &ids {
                let Some(pane) = self.panes.get(&id) else { continue };
                let PaneKind::Terminal(tp) = &pane.kind else { continue };
                let s = &tp.stopq;
                let state = if s.stopping {
                    AgentState::Stopping
                } else if s.busy {
                    AgentState::Working
                } else if s.paused {
                    AgentState::Stopped
                } else {
                    AgentState::Idle
                };
                let thread = threads::pane_thread(id);
                // Skip plain shells: idle panes that never reported a jcode state.
                if state == AgentState::Idle && thread.is_none() && !s.is_jcode() {
                    continue;
                }
                let project = projects::pane_project_dir(id)
                    .map(|d| projects::folder_name(&d))
                    .or_else(|| self.tab_project_name(ti))
                    .unwrap_or_else(|| tab.title.clone());
                let summary = thread
                    .as_deref()
                    .and_then(threads::thread_summary)
                    .filter(|t| !t.trim().is_empty())
                    .unwrap_or_else(|| agent_notify::pane_name(&pane.title));
                out.push(ActiveAgent {
                    pane: id,
                    project,
                    summary,
                    state,
                    elapsed: s.elapsed.clone(),
                    queued: s.queued,
                    focused: ti == self.active_tab && id == focused,
                    remote: false,
                });
            }
        }
        out.sort_by_key(|a| a.state.rank());
        out
    }

    /// This window's agents plus the other windows' ones, working first (stable: local first).
    pub fn all_agents(&self) -> Vec<ActiveAgent> {
        let mut out = self.active_agents();
        out.extend(self.peer_agents.iter().filter(|a| !self.panes.contains_key(&a.pane)).cloned());
        out.sort_by_key(|a| a.state.rank());
        out
    }

    /// Whether `id` is a pane of another window shown in the ACTIVE section.
    pub fn is_peer_agent(&self, id: PaneId) -> bool {
        !self.panes.contains_key(&id) && self.peer_agents.iter().any(|a| a.pane == id)
    }

    /// Show the tab holding `id` and focus that pane. Returns false when it is gone.
    pub fn focus_pane(&mut self, id: PaneId) -> bool {
        let Some(idx) = self.tabs.iter().position(|t| t.root.contains(id)) else { return false };
        self.active_tab = idx;
        self.tabs[idx].focused_pane = id;
        self.clear_active_unread();
        self.agent_notify.seen(id);
        true
    }
}

fn push(text: &mut Vec<OverlayTextLine>, x: f32, y: f32, s: String, fg: Rgb, bg: Rgb) {
    text.push(OverlayTextLine { x: x.round(), y: y.round(), text: s, fg, bg });
}

/// Height of one two-line agent row.
pub fn row_height(cell_h: f32) -> f32 {
    (cell_h * 2.0 + 10.0).round()
}

/// Draw the ACTIVE rows below a header at `cur_y`; returns the new `cur_y`.
#[allow(clippy::too_many_arguments)]
pub fn build_section(
    agents: &[ActiveAgent],
    m: &SectionMetrics,
    mut cur_y: f32,
    hover: Option<(f32, f32)>,
    pal: &StudioPalette,
    rects: &mut Vec<OverlayRect>,
    text: &mut Vec<OverlayTextLine>,
    zones: &mut Vec<(PaneRect, SidebarHit)>,
) -> f32 {
    let (cw, ch) = (m.cell_w.max(1.0), m.cell_h);
    let h = row_height(ch);
    let hover_bg = pal.hover_on(pal.sidebar_bg);
    let max_chars = ((m.inner_w - 16.0) / cw).floor().max(4.0) as usize;
    for a in agents.iter().take(MAX_ROWS) {
        if cur_y + h >= m.limit_y {
            break;
        }
        let r = PaneRect::new(m.pad_x, cur_y, m.inner_w, h);
        let hovered = is_hover(hover, r);
        let bg = if a.focused {
            pal.pill_active_bg
        } else if hovered {
            hover_bg
        } else {
            pal.sidebar_bg
        };
        if a.focused || hovered {
            chrome::rounded_rect(rects, r, bg);
        }
        if a.focused {
            chrome::fill(rects, PaneRect::new(r.x, r.y + 3.0, 2.0, (r.height - 6.0).max(1.0)), pal.accent);
        }

        let y1 = r.y + 4.0;
        let y2 = y1 + ch + 2.0;
        let x = r.x + 8.0;

        // Stop / Resume button on the first line, right aligned.
        let button = match a.state {
            AgentState::Working => Some(("Stop", SidebarHit::StopAgent(a.pane), pal.danger)),
            AgentState::Stopped => Some(("Resume", SidebarHit::ResumeAgent(a.pane), pal.accent)),
            AgentState::Stopping | AgentState::Idle => None,
        };
        let mut name_room = max_chars.saturating_sub(2);
        if let Some((label, hit, tint)) = button {
            let bw = text_px(label.len(), cw) + 12.0;
            let b = PaneRect::new((r.x + r.width - bw - 4.0).round(), (y1 - 2.0).round(), bw, (ch + 4.0).round());
            if b.x > x + text_px(6, cw) {
                let bh = is_hover(hover, b);
                let inner = if bh { chrome::mix(bg, tint, 0.22) } else { bg };
                let border = if bh { tint } else { chrome::mix(tint, bg, 0.4) };
                chrome::rounded_outline(rects, b, border, inner);
                push(text, b.x + 6.0, y1, label.to_string(), if bh { pal.text_primary } else { tint }, inner);
                // Button zone first: hit testing takes the first match.
                zones.push((b, hit));
                name_room = (((b.x - x) / cw).floor() as usize).saturating_sub(3);
            }
        }

        let dot = match a.state {
            AgentState::Working => pal.warning,
            AgentState::Stopping | AgentState::Stopped => pal.danger,
            AgentState::Idle => pal.success,
        };
        push(text, x, y1, "\u{25cf}".to_string(), dot, bg);
        if name_room >= 2 {
            push(text, x + text_px(2, cw), y1, icons::clip_cells(&a.project, name_room), pal.text_primary, bg);
        }

        let detail = if a.summary.is_empty() {
            a.status()
        } else {
            format!("{} \u{00b7} {}", a.status(), a.summary)
        };
        let room = max_chars.saturating_sub(2);
        if room >= 3 {
            push(text, x + text_px(2, cw), y2, icons::clip_cells(&detail, room), pal.text_muted, bg);
        }

        zones.push((r, SidebarHit::FocusAgent(a.pane)));
        cur_y += h + 2.0;
    }
    cur_y
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::theme::StudioProfile;

    fn agent(id: u64, state: AgentState) -> ActiveAgent {
        ActiveAgent {
            pane: PaneId(id),
            project: format!("proj{id}"),
            summary: "Fix Sidebar Layout".into(),
            state,
            elapsed: "~9s".into(),
            queued: 0,
            focused: false,
            remote: false,
        }
    }

    #[test]
    fn status_words() {
        assert_eq!(agent(1, AgentState::Working).status(), "Working ~9s");
        assert_eq!(agent(1, AgentState::Stopped).status(), "Stopped");
        let mut a = agent(1, AgentState::Working);
        a.queued = 2;
        assert_eq!(a.status(), "Working ~9s, 2 queued");
    }

    #[test]
    fn rows_have_buttons_and_focus_zones() {
        let pal = StudioProfile::default().palette();
        let m = SectionMetrics {
            pad_x: 10.0,
            inner_w: 220.0,
            row_h: 22.0,
            cell_w: 8.0,
            cell_h: 16.0,
            limit_y: 2000.0,
            draw_header: false,
        };
        let agents =
            [agent(1, AgentState::Working), agent(2, AgentState::Stopped), agent(3, AgentState::Idle)];
        let (mut rects, mut text, mut zones) = (Vec::new(), Vec::new(), Vec::new());
        let end = build_section(&agents, &m, 0.0, None, &pal, &mut rects, &mut text, &mut zones);
        assert!(end >= 3.0 * row_height(16.0));
        let hit = |h: SidebarHit| zones.iter().find(|(_, z)| *z == h).map(|(r, _)| *r);
        let stop = hit(SidebarHit::StopAgent(PaneId(1))).expect("stop button");
        let resume = hit(SidebarHit::ResumeAgent(PaneId(2))).expect("resume button");
        assert!(hit(SidebarHit::StopAgent(PaneId(3))).is_none() && hit(SidebarHit::ResumeAgent(PaneId(3))).is_none());
        for id in 1..=3 {
            assert!(hit(SidebarHit::FocusAgent(PaneId(id))).is_some());
        }
        // The button wins over the row underneath it.
        let first = |x: f32, y: f32| zones.iter().find(|(r, _)| r.contains(x, y)).map(|(_, h)| h.clone());
        assert_eq!(first(stop.x + 2.0, stop.y + 2.0), Some(SidebarHit::StopAgent(PaneId(1))));
        assert_eq!(first(resume.x + 2.0, resume.y + 2.0), Some(SidebarHit::ResumeAgent(PaneId(2))));
        assert_eq!(first(14.0, 2.0), Some(SidebarHit::FocusAgent(PaneId(1))));
        assert!(text.iter().any(|l| l.text == "proj1"));
        assert!(text.iter().any(|l| l.text.starts_with("Working ~9s \u{00b7} Fix")));
    }
}
