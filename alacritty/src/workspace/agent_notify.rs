//! Background awareness for jcode turns (spec IMP-007 / CON-006).
//!
//! jcode reports its turn state in the terminal title (see `stop_queue`). When a turn that ran
//! for at least [`MIN_TURN`] ends while the user is not looking at it (window unfocused, or the
//! pane sits in a background tab), jcode+ marks the pane unread, raises the window urgency hint,
//! shows a native OS notification (unfocused window only) or an in-window toast (background
//! tab), and remembers the pane so `Ctrl+Shift+J` jumps straight to it.
//!
//! Polling is title-only (no grid access) and runs once per event batch.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::workspace::layout::PaneId;
use crate::workspace::{PaneKind, Workspace};

/// Turns shorter than this never notify (quick replies are not "long tasks").
pub const MIN_TURN: Duration = Duration::from_secs(10);

/// How the user is (not) watching a pane when its turn ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Visibility {
    /// Visible pane in a focused window: no alert.
    Watching,
    /// Window focused, pane hidden in a background tab: in-window toast.
    Background,
    /// Window not focused: OS notification + urgency hint.
    Away,
}

/// A finished jcode turn that should alert the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finished {
    pub pane: PaneId,
    pub name: String,
    pub took: Duration,
    pub visibility: Visibility,
}

impl Finished {
    pub fn os_title(&self) -> String {
        format!("jcode finished: {}", self.name)
    }

    pub fn os_body(&self) -> String {
        format!("Turn completed after {}. Ctrl+Shift+J jumps to it.", fmt_duration(self.took))
    }

    pub fn toast(&self) -> String {
        format!("{} finished after {} (Ctrl+Shift+J to jump)", self.name, fmt_duration(self.took))
    }
}

/// Per-window turn tracker.
#[derive(Debug)]
pub struct AgentNotify {
    /// Panes currently running a turn, and since when.
    busy_since: HashMap<PaneId, Instant>,
    /// Most recently finished unseen panes, newest last.
    pub finished: Vec<PaneId>,
    /// OS window focus (kept in sync from window focus events).
    pub window_focused: bool,
}

impl Default for AgentNotify {
    fn default() -> Self {
        Self { busy_since: HashMap::new(), finished: Vec::new(), window_focused: true }
    }
}

impl AgentNotify {
    /// Feed one pane's busy flag. Returns the turn length when a turn just ended.
    pub fn observe(&mut self, pane: PaneId, busy: bool, now: Instant) -> Option<Duration> {
        match (busy, self.busy_since.get(&pane).copied()) {
            (true, None) => {
                self.busy_since.insert(pane, now);
                None
            },
            (false, Some(start)) => {
                self.busy_since.remove(&pane);
                Some(now.saturating_duration_since(start))
            },
            _ => None,
        }
    }

    /// Forget panes that no longer exist.
    pub fn retain(&mut self, alive: impl Fn(PaneId) -> bool) {
        self.busy_since.retain(|id, _| alive(*id));
        self.finished.retain(|id| alive(*id));
    }

    /// Remember a finished pane as the newest jump target.
    pub fn push_finished(&mut self, pane: PaneId) {
        self.finished.retain(|id| *id != pane);
        self.finished.push(pane);
        if self.finished.len() > 32 {
            self.finished.remove(0);
        }
    }

    /// A pane was looked at: it is no longer a jump target.
    pub fn seen(&mut self, pane: PaneId) {
        self.finished.retain(|id| *id != pane);
    }
}

/// Whether a finished turn of `took` should alert given how it is watched.
pub fn should_alert(took: Duration, visibility: Visibility, enabled: bool) -> bool {
    enabled && took >= MIN_TURN && visibility != Visibility::Watching
}

/// `45s`, `3m 05s`, `1h 02m`.
pub fn fmt_duration(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m {:02}s", s / 60, s % 60)
    } else {
        format!("{}h {:02}m", s / 3600, (s % 3600) / 60)
    }
}

/// Human pane name from jcode's title (`jcode/citadel Rat · last ~19s` -> `jcode/citadel Rat`).
pub fn pane_name(title: &str) -> String {
    let base = title.rsplit_once('\u{00b7}').map_or(title, |(head, _)| head).trim();
    if base.is_empty() { "jcode".to_string() } else { base.to_string() }
}

impl Workspace {
    /// Detect jcode turns that just ended. Marks unseen panes unread and records them for
    /// `jump_to_finished`. Returns the turns that should alert the user.
    pub fn agent_notify_poll(&mut self) -> Vec<Finished> {
        self.stopq_poll();
        let now = Instant::now();
        let window_focused = self.agent_notify.window_focused;
        let enabled = self.profile.agent_notify;
        let active = self.active_pane_id();
        let mut visible = Vec::new();
        self.active_tab().root.leaf_ids(&mut visible);

        let mut out = Vec::new();
        let ids: Vec<PaneId> = self.panes.keys().copied().collect();
        for id in ids {
            let Some(pane) = self.panes.get_mut(&id) else { continue };
            let busy = matches!(&pane.kind, PaneKind::Terminal(tp) if tp.stopq.busy);
            let Some(took) = self.agent_notify.observe(id, busy, now) else { continue };
            let visibility = if !window_focused {
                Visibility::Away
            } else if visible.contains(&id) {
                Visibility::Watching
            } else {
                Visibility::Background
            };
            log::debug!("agent_notify: pane {id:?} finished after {took:?} ({visibility:?})");
            if visibility == Visibility::Watching || took < MIN_TURN {
                continue;
            }
            // Unread dot on the tab / sidebar until the pane is looked at.
            if !(window_focused && id == active) {
                pane.has_unread = true;
            }
            self.agent_notify.push_finished(id);
            if should_alert(took, visibility, enabled) {
                // The pane's own title (the tab title only follows the active pane).
                let name = match &pane.kind {
                    PaneKind::Terminal(tp) => {
                        tp.terminal.try_lock_unfair().and_then(|t| t.title().map(pane_name))
                    },
                    PaneKind::Info(_) => None,
                }
                .unwrap_or_else(|| pane_name(&pane.title));
                out.push(Finished { pane: id, name, took, visibility });
            }
        }

        let panes = &self.panes;
        self.agent_notify.retain(|id| panes.contains_key(&id));
        if window_focused {
            self.agent_notify.seen(active);
        }
        out
    }

    /// Focus the most recently finished unseen jcode pane. Returns false when there is none.
    pub fn jump_to_finished(&mut self) -> bool {
        while let Some(id) = self.agent_notify.finished.pop() {
            let Some(tab_idx) = self.tabs.iter().position(|t| t.root.contains(id)) else {
                continue;
            };
            self.active_tab = tab_idx;
            self.tabs[tab_idx].focused_pane = id;
            self.clear_active_unread();
            return true;
        }
        false
    }

    /// Keybind toggle for finished-turn notifications (saved to studio.toml). Returns the
    /// toast text describing the new state.
    pub fn toggle_agent_notify(&mut self) -> &'static str {
        self.profile.agent_notify = !self.profile.agent_notify;
        let profile = self.profile.clone();
        std::thread::spawn(move || {
            if let Err(err) = profile.save() {
                log::warn!("studio.toml save failed: {err}");
            }
        });
        if self.profile.agent_notify {
            "Agent finish notifications on"
        } else {
            "Agent finish notifications off"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracks_turn_length() {
        let mut n = AgentNotify::default();
        let t0 = Instant::now();
        let p = PaneId(7);
        assert_eq!(n.observe(p, false, t0), None);
        assert_eq!(n.observe(p, true, t0), None);
        assert_eq!(n.observe(p, true, t0 + Duration::from_secs(5)), None, "still busy");
        assert_eq!(n.observe(p, false, t0 + Duration::from_secs(12)), Some(Duration::from_secs(12)));
        assert_eq!(n.observe(p, false, t0 + Duration::from_secs(13)), None, "only once");
    }

    #[test]
    fn alert_rules() {
        let long = Duration::from_secs(30);
        assert!(should_alert(long, Visibility::Away, true));
        assert!(should_alert(long, Visibility::Background, true));
        assert!(!should_alert(long, Visibility::Watching, true));
        assert!(!should_alert(long, Visibility::Away, false), "disabled");
        assert!(!should_alert(Duration::from_secs(9), Visibility::Away, true), "short turn");
    }

    #[test]
    fn finished_stack_is_unique_and_newest_last() {
        let mut n = AgentNotify::default();
        n.push_finished(PaneId(1));
        n.push_finished(PaneId(2));
        n.push_finished(PaneId(1));
        assert_eq!(n.finished, vec![PaneId(2), PaneId(1)]);
        n.seen(PaneId(1));
        assert_eq!(n.finished, vec![PaneId(2)]);
        n.retain(|id| id != PaneId(2));
        assert!(n.finished.is_empty());
    }

    #[test]
    fn formats() {
        assert_eq!(fmt_duration(Duration::from_secs(45)), "45s");
        assert_eq!(fmt_duration(Duration::from_secs(185)), "3m 05s");
        assert_eq!(fmt_duration(Duration::from_secs(3720)), "1h 02m");
        assert_eq!(pane_name("jcode/citadel Rat \u{00b7} last ~19s"), "jcode/citadel Rat");
        assert_eq!(pane_name("plain"), "plain");
        assert_eq!(pane_name(" \u{00b7} work"), "jcode");
    }
}
