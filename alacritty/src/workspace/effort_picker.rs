//! Top-bar reasoning effort picker: a compact `gauge + level` pill left of the model pill that
//! opens a small dropdown of the effort levels jcode accepts (`/effort <level>`).
//!
//! Levels verified against the jcode binary: `none|minimal|low|medium|high|xhigh|max`.
//! Anthropic rejects `minimal`, so it is only offered for non-Anthropic providers.

use std::path::PathBuf;
use std::sync::OnceLock;

use winit::keyboard::Key;

use crate::display::{OverlayRect, OverlayTextLine};
use crate::workspace::chrome;
use crate::workspace::dropdown::{Dropdown, DropdownEvent, DropdownItem};
use crate::workspace::layout::PaneRect;
use crate::workspace::theme::StudioPalette;

/// `(level id, display label)` in ascending order.
pub const LEVELS: &[(&str, &str)] = &[
    ("none", "None"),
    ("minimal", "Minimal"),
    ("low", "Low"),
    ("medium", "Medium"),
    ("high", "High"),
    ("xhigh", "XHigh"),
    ("max", "Max"),
];

pub const ANTHROPIC_ENV: &str = "JCODE_ANTHROPIC_REASONING_EFFORT";
pub const OPENAI_ENV: &str = "JCODE_OPENAI_REASONING_EFFORT";

/// Label shown when no effort is known.
const UNSET_LABEL: &str = "Effort";
/// Longest label in chars (fixed pill width so the top bar never jumps).
const MAX_LABEL_CHARS: usize = 7;
const GAUGE_BARS: usize = 5;
const BAR_W: f32 = 2.0;
const BAR_GAP: f32 = 1.0;
const PAD: f32 = 8.0;

/// Canonical level id for user/config input (`Med`, `x-high`...).
pub fn normalize(level: &str) -> Option<&'static str> {
    let l = level.trim().to_ascii_lowercase().replace(['-', '_', ' '], "");
    let l = match l.as_str() {
        "med" => "medium",
        "extrahigh" => "xhigh",
        "off" => "none",
        other => other,
    };
    LEVELS.iter().find(|(id, _)| *id == l).map(|(id, _)| *id)
}

pub fn label_for(level: Option<&str>) -> &'static str {
    level
        .and_then(|l| LEVELS.iter().find(|(id, _)| *id == l))
        .map_or(UNSET_LABEL, |(_, label)| *label)
}

/// Whether a provider id belongs to the Anthropic family (allocation free, runs per frame).
pub fn is_anthropic(provider: Option<&str>) -> bool {
    let has = |hay: &str, needle: &str| {
        hay.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
    };
    provider.is_none_or(|p| has(p, "claude") || has(p, "anthropic"))
}

/// Levels offered for `provider`.
pub fn levels_for(provider: Option<&str>) -> impl Iterator<Item = &'static (&'static str, &'static str)> {
    let anthropic = is_anthropic(provider);
    LEVELS.iter().filter(move |(id, _)| !(anthropic && *id == "minimal"))
}

/// Number of lit gauge bars (0..=5) for a level.
pub fn gauge_fill(level: Option<&str>) -> usize {
    match level {
        Some("minimal") | Some("low") => 1,
        Some("medium") => 2,
        Some("high") => 3,
        Some("xhigh") => 4,
        Some("max") => 5,
        _ => 0,
    }
}

/// Bytes typed into a running jcode TUI to switch its reasoning effort.
pub fn effort_command(level: &str) -> Vec<u8> {
    format!("/effort {level}\r").into_bytes()
}

/// Environment for newly spawned jcode panes. `minimal` is OpenAI only.
pub fn spawn_env(level: &str) -> Vec<(String, String)> {
    let mut env = vec![(OPENAI_ENV.to_string(), level.to_string())];
    if level != "minimal" {
        env.push((ANTHROPIC_ENV.to_string(), level.to_string()));
    }
    env
}

/// Effort settings read from jcode's own `config.toml`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JcodeEffortConfig {
    pub default_provider: Option<String>,
    pub anthropic: Option<&'static str>,
    pub openai: Option<&'static str>,
}

impl JcodeEffortConfig {
    pub fn parse(raw: &str) -> Self {
        let Ok(value) = raw.parse::<toml::Table>() else { return Self::default() };
        let get = |key: &str| {
            value
                .get("provider")
                .and_then(|p| p.get(key))
                .or_else(|| value.get(key))
                .and_then(|v| v.as_str())
        };
        Self {
            default_provider: get("default_provider").map(str::to_string),
            anthropic: get("anthropic_reasoning_effort").and_then(normalize),
            openai: get("openai_reasoning_effort").and_then(normalize),
        }
    }

    /// Effort jcode would use for `provider` (falls back to the configured default provider).
    pub fn effort_for(&self, provider: Option<&str>) -> Option<&'static str> {
        let provider = provider.or(self.default_provider.as_deref());
        if is_anthropic(provider) { self.anthropic } else { self.openai }
    }
}

fn jcode_config_path() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("JCODE_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(home).join("config.toml"));
    }
    home::home_dir().map(|h| h.join(".jcode").join("config.toml"))
}

/// jcode config, read once per process (small file; prewarmed off the UI thread by
/// [`prewarm_config`]).
pub fn jcode_config() -> &'static JcodeEffortConfig {
    CONFIG.get_or_init(|| {
        jcode_config_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|raw| JcodeEffortConfig::parse(&raw))
            .unwrap_or_default()
    })
}

static CONFIG: OnceLock<JcodeEffortConfig> = OnceLock::new();

fn config_if_loaded() -> Option<&'static JcodeEffortConfig> {
    CONFIG.get()
}

/// Load the jcode config on a background thread so the first frame never touches the disk.
pub fn prewarm_config() {
    let _ = std::thread::Builder::new().name("jcode-effort-config".into()).spawn(|| {
        jcode_config();
    });
}

/// Effective effort: the persisted pick, else jcode's configured effort for the provider.
/// Never blocks: before the background load finishes only the pick is used.
pub fn current_effort(picked: Option<&'static str>, provider: Option<&str>) -> Option<&'static str> {
    picked.or_else(|| config_if_loaded().and_then(|c| c.effort_for(provider)))
}

pub fn build_items(provider: Option<&str>, current: Option<&str>) -> Vec<DropdownItem> {
    let config_default = config_if_loaded().and_then(|c| c.effort_for(provider));
    levels_for(provider)
        .map(|(id, label)| DropdownItem::Option {
            label: (*label).to_string(),
            value: (*id).to_string(),
            detail: (config_default == Some(*id)).then(|| "config".into()),
            selected: current == Some(*id),
        })
        .collect()
}

pub struct EffortPicker {
    pub dropdown: Dropdown,
    /// Pill rect from the last frame.
    pub pill: Option<PaneRect>,
    /// Level explicitly picked by the user (persisted as `last_effort`).
    pub picked: Option<&'static str>,
    cursor: (f32, f32),
}

impl Default for EffortPicker {
    fn default() -> Self {
        let mut dropdown = Dropdown::new("");
        dropdown.searchable = false;
        dropdown.min_chars = 14;
        let picked = crate::workspace::theme::StudioProfile::load_or_default()
            .last_effort
            .as_deref()
            .and_then(normalize);
        prewarm_config();
        Self { dropdown, pill: None, picked, cursor: (0.0, 0.0) }
    }
}

impl EffortPicker {
    pub fn is_open(&self) -> bool {
        self.dropdown.open
    }

    /// Fixed pill width (independent of the level so the bar layout is stable).
    pub fn desired_width(cw: f32) -> f32 {
        let cw = cw.max(1.0);
        let gauge = GAUGE_BARS as f32 * (BAR_W + BAR_GAP);
        (PAD * 2.0 + gauge + 6.0 + (MAX_LABEL_CHARS + 2) as f32 * cw).round()
    }

    pub fn toggle(&mut self, provider: Option<&str>, current: Option<&str>) {
        if self.dropdown.open {
            self.dropdown.close();
        } else {
            self.dropdown.open_with(build_items(provider, current));
        }
    }

    /// Draw the pill with its right edge at `right`.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        &mut self,
        right: f32,
        slot: PaneRect,
        text_y: f32,
        current: Option<&str>,
        cw: f32,
        ch: f32,
        pal: &StudioPalette,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) {
        let cw1 = cw.max(1.0);
        let label = label_for(current);
        let w = Self::desired_width(cw);
        if w > right - slot.x + 0.5 {
            self.pill = None;
            return;
        }
        let pill = PaneRect::new((right - w).round(), slot.y, w, slot.height);
        let open = self.dropdown.open;
        let hovered = pill.contains(self.cursor.0, self.cursor.1);
        let bg = if open || hovered { pal.pill_active_bg } else { pal.pill_bg };
        let border = if open { pal.border_focus } else { pal.border };
        chrome::rounded_outline(rects, pill, border, bg);

        // Gauge: ascending bars, lit up to the level.
        let lit = gauge_fill(current);
        let max_h = (ch * 0.7).round().max(6.0);
        let base_y = (text_y + (ch + max_h) * 0.5).round();
        let mut gx = (pill.x + PAD).round();
        for i in 0..GAUGE_BARS {
            let h = (max_h * (i as f32 + 2.0) / (GAUGE_BARS as f32 + 1.0)).round().max(2.0);
            let color = if i < lit { pal.accent } else { pal.border_focus };
            chrome::fill(rects, PaneRect::new(gx, base_y - h, BAR_W, h), color);
            gx += BAR_W + BAR_GAP;
        }

        text.push(OverlayTextLine {
            x: (gx + 5.0).round(),
            y: text_y,
            text: label.to_string(),
            fg: if current.is_some() { pal.text_primary } else { pal.text_muted },
            bg,
        });
        text.push(OverlayTextLine {
            x: (pill.x + pill.width - PAD - cw1).round(),
            y: text_y,
            text: crate::workspace::icons::dropdown_arrow(open).into(),
            fg: pal.text_muted,
            bg,
        });
        self.pill = Some(pill);
    }

    /// Left press. Returns `(consumed, picked level)`.
    pub fn handle_click(
        &mut self,
        px: f32,
        py: f32,
        provider: Option<&str>,
        current: Option<&str>,
    ) -> (bool, Option<String>) {
        if self.pill.is_some_and(|p| p.contains(px, py)) {
            self.toggle(provider, current);
            return (true, None);
        }
        match self.dropdown.handle_click(px, py) {
            DropdownEvent::Ignored => (false, None),
            DropdownEvent::Selected(v) => (true, Some(v)),
            DropdownEvent::Changed | DropdownEvent::Closed => (true, None),
        }
    }

    /// Keyboard while open. `None` when not consumed.
    pub fn handle_key(&mut self, key: &Key, ctrl_or_alt: bool) -> Option<Option<String>> {
        match self.dropdown.handle_key(key, ctrl_or_alt) {
            DropdownEvent::Ignored => None,
            DropdownEvent::Selected(v) => Some(Some(v)),
            _ => Some(None),
        }
    }

    /// Cursor tracking. True only when something visibly changed.
    pub fn handle_cursor_moved(&mut self, px: f32, py: f32) -> bool {
        let was_hover = self.pill.is_some_and(|p| p.contains(self.cursor.0, self.cursor.1));
        self.cursor = (px, py);
        let is_hover = self.pill.is_some_and(|p| p.contains(px, py));
        let row = self.dropdown.handle_hover(px, py);
        row || was_hover != is_hover
    }

    pub fn handle_scroll(&mut self, lines: isize) -> bool {
        if !self.dropdown.open {
            return false;
        }
        self.dropdown.handle_scroll(self.cursor.0, self.cursor.1, lines);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::NamedKey;

    #[test]
    fn normalizes_and_labels() {
        assert_eq!(normalize("Med"), Some("medium"));
        assert_eq!(normalize("x-high"), Some("xhigh"));
        assert_eq!(normalize("XHIGH"), Some("xhigh"));
        assert_eq!(normalize("bogus"), None);
        assert_eq!(label_for(Some("xhigh")), "XHigh");
        assert_eq!(label_for(None), "Effort");
        assert!(LEVELS.iter().all(|(_, l)| l.chars().count() <= MAX_LABEL_CHARS));
        assert_eq!(gauge_fill(Some("medium")), 2);
        assert_eq!(gauge_fill(None), 0);
    }

    #[test]
    fn levels_depend_on_provider() {
        let claude: Vec<_> = levels_for(Some("claude")).map(|(id, _)| *id).collect();
        assert_eq!(claude, ["none", "low", "medium", "high", "xhigh", "max"]);
        assert!(levels_for(Some("openai")).any(|(id, _)| *id == "minimal"));
    }

    #[test]
    fn command_and_env() {
        assert_eq!(effort_command("high"), b"/effort high\r".to_vec());
        let env = spawn_env("high");
        assert!(env.contains(&(ANTHROPIC_ENV.into(), "high".into())));
        assert!(env.contains(&(OPENAI_ENV.into(), "high".into())));
        assert_eq!(spawn_env("minimal"), vec![(OPENAI_ENV.to_string(), "minimal".to_string())]);
    }

    #[test]
    fn parses_jcode_config() {
        let raw = "[provider]\ndefault_provider = \"claude-oauth\"\n\
                   openai_reasoning_effort = \"low\"\nanthropic_reasoning_effort = \"Medium\"\n";
        let cfg = JcodeEffortConfig::parse(raw);
        assert_eq!(cfg.effort_for(None), Some("medium"));
        assert_eq!(cfg.effort_for(Some("claude")), Some("medium"));
        assert_eq!(cfg.effort_for(Some("openai")), Some("low"));
        assert_eq!(JcodeEffortConfig::parse("not toml ["), JcodeEffortConfig::default());
    }

    #[test]
    fn dropdown_picks_level() {
        let mut p = EffortPicker::default();
        p.toggle(Some("claude"), Some("medium"));
        assert!(p.is_open());
        assert_eq!(p.dropdown.cursor_value().as_deref(), Some("medium"));
        // Typing does not filter a non-searchable list.
        p.handle_key(&Key::Character("x".into()), false);
        assert_eq!(p.dropdown.visible_items().count(), 6);
        p.handle_key(&Key::Named(NamedKey::ArrowDown), false);
        assert_eq!(p.handle_key(&Key::Named(NamedKey::Enter), false), Some(Some("high".into())));
        assert!(!p.is_open());
    }
}
