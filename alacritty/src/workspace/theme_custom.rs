//! Custom themes: the human-editable `*.jcode-theme.toml` format, the user themes store
//! (`<config>/themes/`), share codes (`jcode-theme:<base64>`), native file dialogs, and the
//! terminal color mapping shared by built-in and user themes.
//!
//! Format (every key optional, missing keys inherit from `meta.base`):
//!
//! ```toml
//! [meta]
//! name = "My Theme"
//! base = "Onyx Black"
//! [ui]
//! accent = "#ff5cab"
//! ```

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::SystemTime;

use crate::config::UiConfig;
use crate::config::color::{BrightColors, FocusedMatchColors, MatchColors, NormalColors};
use crate::config::jcode::studio_config_dir;
use crate::display::color::{CellRgb, Rgb};
use crate::workspace::projects::PickSlot;
use crate::workspace::theme::{StudioPalette, StudioProfile, StudioStyle, StudioThemeId};

/// File suffix of theme files in the themes folder.
pub const EXT: &str = ".jcode-theme.toml";
/// Prefix of share codes.
pub const SHARE_PREFIX: &str = "jcode-theme:";
/// Largest theme file / share payload accepted.
const MAX_THEME_BYTES: usize = 256 * 1024;

static REV: AtomicU64 = AtomicU64::new(1);

/// Fresh revision stamp (identifies one version of a theme for cheap equality).
pub fn next_rev() -> u64 {
    REV.fetch_add(1, Ordering::Relaxed)
}

// ---------------------------------------------------------------------------------------------
// Theme model
// ---------------------------------------------------------------------------------------------

/// Terminal colors. `None` follows the UI palette (foreground, background, ANSI 0-4, 6, 7) or
/// the user's own config (magenta, bright colors, cursor, selection, search).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TermColors {
    pub foreground: Option<Rgb>,
    pub background: Option<Rgb>,
    pub ansi: [Option<Rgb>; 16],
    pub cursor: Option<Rgb>,
    pub cursor_text: Option<Rgb>,
    pub selection: Option<Rgb>,
    pub selection_text: Option<Rgb>,
    pub search_match: Option<Rgb>,
    pub search_match_text: Option<Rgb>,
    pub search_focused: Option<Rgb>,
    pub search_focused_text: Option<Rgb>,
}

impl TermColors {
    /// Terminal colors encoded in a built-in style layer.
    pub fn from_style(style: &StudioStyle) -> Self {
        let mut t = Self::default();
        if let Some((text, cursor)) = style.cursor {
            t.cursor_text = Some(text);
            t.cursor = Some(cursor);
        }
        if let Some((text, bg)) = style.selection {
            t.selection_text = Some(text);
            t.selection = Some(bg);
        }
        if let Some(bright) = style.bright {
            for (i, c) in bright.into_iter().enumerate() {
                t.ansi[8 + i] = Some(c);
            }
        }
        t.ansi[5] = style.magenta;
        t
    }
}

/// A fully resolved theme (built-in or user).
#[derive(Clone, Debug, PartialEq)]
pub struct ThemeDef {
    pub name: String,
    pub author: String,
    pub version: String,
    pub description: String,
    /// Theme this one inherits from (`meta.base`).
    pub base: Option<String>,
    /// Built-in at the root of the inheritance chain (share codes diff against it).
    pub root: StudioThemeId,
    /// UI palette and style layer. `style.cursor/selection/bright/magenta` are unused here,
    /// terminal colors live in `term`.
    pub palette: StudioPalette,
    pub term: TermColors,
    /// Suggested terminal font family / size (applied with the theme).
    pub font_family: Option<String>,
    pub font_size: Option<f32>,
    /// Revision stamp, bumped on every edit or reload.
    pub rev: u64,
}

impl ThemeDef {
    /// Built-in theme in the custom-theme model.
    pub fn builtin(id: StudioThemeId) -> Self {
        let mut palette = id.palette();
        let term = TermColors::from_style(&palette.style);
        palette.style.cursor = None;
        palette.style.selection = None;
        palette.style.bright = None;
        palette.style.magenta = None;
        Self {
            name: id.name().to_string(),
            author: "jcode+".into(),
            version: "1.0".into(),
            description: String::new(),
            base: None,
            root: id,
            palette,
            term,
            font_family: None,
            font_size: None,
            rev: 0,
        }
    }

    /// Equal ignoring the revision stamp.
    pub fn same_values(&self, other: &Self) -> bool {
        let mut a = self.clone();
        a.rev = other.rev;
        a == *other
    }

    pub fn bump(&mut self) {
        self.rev = next_rev();
    }
}

/// Active custom theme carried by the studio profile. Compares by name + revision, so the
/// profile broadcast between windows detects edits without comparing whole palettes.
#[derive(Clone, Debug, Default)]
pub struct ActiveTheme(pub Option<Arc<ThemeDef>>);

impl PartialEq for ActiveTheme {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || (a.rev == b.rev && a.name == b.name),
            _ => false,
        }
    }
}

impl ActiveTheme {
    pub fn def(&self) -> Option<&ThemeDef> {
        self.0.as_deref()
    }
}

/// Built-in theme by display name or id (`"Aero Glass"`, `"aero"`, `"T3Code"`).
pub fn builtin_by_name(name: &str) -> Option<StudioThemeId> {
    let norm = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    let want = norm(name);
    StudioThemeId::ALL
        .into_iter()
        .find(|id| norm(id.name()) == want || norm(&format!("{id:?}")) == want)
}

fn builtin_names() -> String {
    StudioThemeId::ALL.iter().map(|t| t.name()).collect::<Vec<_>>().join(", ")
}

// ---------------------------------------------------------------------------------------------
// Key table
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Color,
    /// Color that may be `auto` (follow the UI palette / user config).
    OptColor,
    Num { min: f32, max: f32, step: f32, int: bool },
    Bool,
    Text,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Val {
    Color(Rgb),
    Opt(Option<Rgb>),
    Num(f32),
    Bool(bool),
    Text(String),
}

pub struct KeyDef {
    pub section: &'static str,
    pub key: &'static str,
    pub group: &'static str,
    pub label: &'static str,
    pub kind: Kind,
    pub get: fn(&ThemeDef) -> Val,
    pub set: fn(&mut ThemeDef, Val),
}

pub const G_INFO: &str = "Theme info";
pub const G_SURF: &str = "UI surfaces";
pub const G_TEXT: &str = "Text";
pub const G_ACCENT: &str = "Accent";
pub const G_STATE: &str = "States";
pub const G_GLASS: &str = "Glass & style";
pub const G_WINDOW: &str = "Window";
pub const G_TERM: &str = "Terminal ANSI";
pub const G_CURSOR: &str = "Cursor & selection";
pub const G_FONT: &str = "Font";

const SECTIONS: [&str; 5] = ["meta", "ui", "window", "terminal", "font"];

const ALPHA: Kind = Kind::Num { min: 0.0, max: 1.0, step: 0.02, int: false };

macro_rules! col {
    ($sec:expr, $key:expr, $g:expr, $l:expr, $($p:ident).+) => {
        KeyDef {
            section: $sec, key: $key, group: $g, label: $l, kind: Kind::Color,
            get: |d| Val::Color(d.$($p).+),
            set: |d, v| { if let Val::Color(c) = v { d.$($p).+ = c; } },
        }
    };
}
macro_rules! num {
    ($sec:expr, $key:expr, $g:expr, $l:expr, $kind:expr, $($p:ident).+) => {
        KeyDef {
            section: $sec, key: $key, group: $g, label: $l, kind: $kind,
            get: |d| Val::Num(d.$($p).+),
            set: |d, v| { if let Val::Num(n) = v { d.$($p).+ = n; } },
        }
    };
}
macro_rules! byte {
    ($key:expr, $l:expr, $min:expr, $max:expr, $($p:ident).+) => {
        KeyDef {
            section: "ui", key: $key, group: G_GLASS, label: $l,
            kind: Kind::Num { min: $min, max: $max, step: 1.0, int: true },
            get: |d| Val::Num(d.$($p).+ as f32),
            set: |d, v| { if let Val::Num(n) = v { d.$($p).+ = n.round().clamp($min, $max) as u8; } },
        }
    };
}
macro_rules! flag {
    ($sec:expr, $key:expr, $g:expr, $l:expr, $($p:ident).+) => {
        KeyDef {
            section: $sec, key: $key, group: $g, label: $l, kind: Kind::Bool,
            get: |d| Val::Bool(d.$($p).+),
            set: |d, v| { if let Val::Bool(b) = v { d.$($p).+ = b; } },
        }
    };
}
macro_rules! opt {
    ($key:expr, $g:expr, $l:expr, $f:ident) => {
        KeyDef {
            section: "terminal", key: $key, group: $g, label: $l, kind: Kind::OptColor,
            get: |d| Val::Opt(d.term.$f),
            set: |d, v| { if let Val::Opt(c) = v { d.term.$f = c; } },
        }
    };
}
macro_rules! ansi {
    ($i:expr, $key:expr, $l:expr) => {
        KeyDef {
            section: "terminal", key: $key, group: G_TERM, label: $l, kind: Kind::OptColor,
            get: |d| Val::Opt(d.term.ansi[$i]),
            set: |d, v| { if let Val::Opt(c) = v { d.term.ansi[$i] = c; } },
        }
    };
}
macro_rules! text {
    ($key:expr, $l:expr, $f:ident) => {
        KeyDef {
            section: "meta", key: $key, group: G_INFO, label: $l, kind: Kind::Text,
            get: |d| Val::Text(d.$f.clone()),
            set: |d, v| { if let Val::Text(s) = v { d.$f = s; } },
        }
    };
}

/// Every editable key, in file/editor order (sections contiguous).
pub static KEYS: &[KeyDef] = &[
    text!("name", "Name", name),
    text!("author", "Author", author),
    text!("version", "Version", version),
    text!("description", "Description", description),
    KeyDef {
        section: "meta",
        key: "base",
        group: G_INFO,
        label: "Based on",
        kind: Kind::Text,
        get: |d| Val::Text(d.base.clone().unwrap_or_default()),
        set: |d, v| {
            if let Val::Text(s) = v {
                d.base = (!s.trim().is_empty()).then(|| s.trim().to_string());
            }
        },
    },
    col!("ui", "window_bg", G_SURF, "Window background", palette.window_bg),
    col!("ui", "sidebar_bg", G_SURF, "Sidebar", palette.sidebar_bg),
    col!("ui", "topbar_bg", G_SURF, "Top bar", palette.topbar_bg),
    col!("ui", "statusbar_bg", G_SURF, "Status bar", palette.statusbar_bg),
    col!("ui", "pane_bg", G_SURF, "Pane background", palette.pane_bg),
    col!("ui", "pane_header_bg", G_SURF, "Pane header", palette.pane_header_bg),
    col!("ui", "pill_bg", G_SURF, "Pill", palette.pill_bg),
    col!("ui", "pill_active_bg", G_SURF, "Pill (active)", palette.pill_active_bg),
    col!("ui", "border", G_SURF, "Border", palette.border),
    col!("ui", "border_focus", G_SURF, "Border (focus)", palette.border_focus),
    col!("ui", "text_primary", G_TEXT, "Text", palette.text_primary),
    col!("ui", "text_muted", G_TEXT, "Muted text", palette.text_muted),
    flag!("ui", "is_light", G_TEXT, "Light theme", palette.is_light),
    col!("ui", "accent", G_ACCENT, "Accent", palette.accent),
    col!("ui", "accent_alt", G_ACCENT, "Accent 2", palette.accent_alt),
    col!("ui", "success", G_STATE, "Success", palette.success),
    col!("ui", "warning", G_STATE, "Warning", palette.warning),
    col!("ui", "danger", G_STATE, "Danger", palette.danger),
    flag!("ui", "glossy", G_GLASS, "Glossy (gradients, glass)", palette.style.glossy),
    byte!("radius", "Corner radius", 0.0, 4.0, palette.style.radius),
    byte!("gradient_steps", "Gradient steps", 1.0, 12.0, palette.style.gradient_steps),
    col!("ui", "bar_top", G_GLASS, "Top bar gradient top", palette.style.bar_top),
    col!("ui", "bar_bottom", G_GLASS, "Top bar gradient bottom", palette.style.bar_bottom),
    num!("ui", "bar_alpha", G_GLASS, "Top bar alpha", ALPHA, palette.style.bar_alpha),
    col!("ui", "status_top", G_GLASS, "Status gradient top", palette.style.status_top),
    col!("ui", "status_bottom", G_GLASS, "Status gradient bottom", palette.style.status_bottom),
    col!("ui", "side_top", G_GLASS, "Sidebar gradient top", palette.style.side_top),
    col!("ui", "side_bottom", G_GLASS, "Sidebar gradient bottom", palette.style.side_bottom),
    num!("ui", "side_alpha", G_GLASS, "Sidebar alpha", ALPHA, palette.style.side_alpha),
    col!("ui", "button_top", G_GLASS, "Button top", palette.style.button_top),
    col!("ui", "button_bottom", G_GLASS, "Button bottom", palette.style.button_bottom),
    num!("ui", "button_alpha", G_GLASS, "Button alpha", ALPHA, palette.style.button_alpha),
    col!("ui", "hover_top", G_GLASS, "Hover top", palette.style.hover_top),
    col!("ui", "hover_bottom", G_GLASS, "Hover bottom", palette.style.hover_bottom),
    num!("ui", "hover_alpha", G_GLASS, "Hover alpha", ALPHA, palette.style.hover_alpha),
    col!("ui", "active_top", G_GLASS, "Active top", palette.style.active_top),
    col!("ui", "active_bottom", G_GLASS, "Active bottom", palette.style.active_bottom),
    num!("ui", "active_alpha", G_GLASS, "Active alpha", ALPHA, palette.style.active_alpha),
    col!("ui", "active_border", G_GLASS, "Active border", palette.style.active_border),
    num!("ui", "active_border_alpha", G_GLASS, "Active border alpha", ALPHA, palette.style.active_border_alpha),
    col!("ui", "primary_top", G_GLASS, "Primary button top", palette.style.primary_top),
    col!("ui", "primary_bottom", G_GLASS, "Primary button bottom", palette.style.primary_bottom),
    num!("ui", "primary_alpha", G_GLASS, "Primary button alpha", ALPHA, palette.style.primary_alpha),
    col!("ui", "primary_text", G_GLASS, "Primary button text", palette.style.primary_text),
    col!("ui", "outer_border", G_GLASS, "Outer border", palette.style.outer_border),
    num!("ui", "outer_border_alpha", G_GLASS, "Outer border alpha", ALPHA, palette.style.outer_border_alpha),
    num!("ui", "edge_alpha", G_GLASS, "Inner edge alpha", ALPHA, palette.style.edge_alpha),
    num!("ui", "gloss_alpha", G_GLASS, "Gloss alpha", ALPHA, palette.style.gloss_alpha),
    num!("ui", "glass_alpha", G_GLASS, "Glass alpha", ALPHA, palette.style.glass_alpha),
    col!("ui", "highlight", G_GLASS, "Highlight", palette.style.highlight),
    col!("ui", "glow", G_GLASS, "Focus glow", palette.style.glow),
    flag!("ui", "text_shadow", G_GLASS, "Text shadow", palette.style.text_shadow),
    col!("ui", "text_shadow_color", G_GLASS, "Text shadow color", palette.style.text_shadow_color),
    flag!("ui", "bubbles", G_GLASS, "Bubbles", palette.style.bubbles),
    num!(
        "window",
        "opacity",
        G_WINDOW,
        "Window opacity",
        Kind::Num { min: 0.3, max: 1.0, step: 0.01, int: false },
        palette.style.window_opacity
    ),
    flag!("window", "blur", G_WINDOW, "Blur behind window", palette.style.window_blur),
    opt!("foreground", G_TERM, "Foreground", foreground),
    opt!("background", G_TERM, "Background", background),
    ansi!(0, "color0", "Black"),
    ansi!(1, "color1", "Red"),
    ansi!(2, "color2", "Green"),
    ansi!(3, "color3", "Yellow"),
    ansi!(4, "color4", "Blue"),
    ansi!(5, "color5", "Magenta"),
    ansi!(6, "color6", "Cyan"),
    ansi!(7, "color7", "White"),
    ansi!(8, "color8", "Bright black"),
    ansi!(9, "color9", "Bright red"),
    ansi!(10, "color10", "Bright green"),
    ansi!(11, "color11", "Bright yellow"),
    ansi!(12, "color12", "Bright blue"),
    ansi!(13, "color13", "Bright magenta"),
    ansi!(14, "color14", "Bright cyan"),
    ansi!(15, "color15", "Bright white"),
    opt!("cursor", G_CURSOR, "Cursor", cursor),
    opt!("cursor_text", G_CURSOR, "Cursor text", cursor_text),
    opt!("selection", G_CURSOR, "Selection", selection),
    opt!("selection_text", G_CURSOR, "Selection text", selection_text),
    opt!("search_match", G_CURSOR, "Search match", search_match),
    opt!("search_match_text", G_CURSOR, "Search match text", search_match_text),
    opt!("search_focused", G_CURSOR, "Focused match", search_focused),
    opt!("search_focused_text", G_CURSOR, "Focused match text", search_focused_text),
    KeyDef {
        section: "font",
        key: "family",
        group: G_FONT,
        label: "Font family",
        kind: Kind::Text,
        get: |d| Val::Text(d.font_family.clone().unwrap_or_default()),
        set: |d, v| {
            if let Val::Text(s) = v {
                d.font_family = (!s.trim().is_empty()).then(|| s.trim().to_string());
            }
        },
    },
    KeyDef {
        section: "font",
        key: "size",
        group: G_FONT,
        label: "Font size (0 = keep)",
        kind: Kind::Num { min: 0.0, max: 32.0, step: 0.25, int: false },
        get: |d| Val::Num(d.font_size.unwrap_or(0.0)),
        set: |d, v| {
            if let Val::Num(n) = v {
                d.font_size = (n > 0.0).then(|| n.clamp(6.0, 32.0));
            }
        },
    },
];

const TERM_ALIASES: [(&str, &str); 22] = [
    ("black", "color0"),
    ("red", "color1"),
    ("green", "color2"),
    ("yellow", "color3"),
    ("blue", "color4"),
    ("magenta", "color5"),
    ("cyan", "color6"),
    ("white", "color7"),
    ("bright_black", "color8"),
    ("bright_red", "color9"),
    ("bright_green", "color10"),
    ("bright_yellow", "color11"),
    ("bright_blue", "color12"),
    ("bright_magenta", "color13"),
    ("bright_cyan", "color14"),
    ("bright_white", "color15"),
    ("cursor_foreground", "cursor_text"),
    ("cursor_background", "cursor"),
    ("selection_foreground", "selection_text"),
    ("selection_background", "selection"),
    ("search_foreground", "search_match_text"),
    ("search_background", "search_match"),
];

/// Index into `KEYS` for `[section] key` (aliases and `-`/`_` tolerated).
pub fn find_key(section: &str, key: &str) -> Option<usize> {
    let key = key.trim().to_ascii_lowercase().replace('-', "_");
    let section = section.trim().to_ascii_lowercase();
    let key = if section == "terminal" {
        TERM_ALIASES.iter().find(|(a, _)| *a == key).map_or(key.clone(), |(_, k)| k.to_string())
    } else {
        key
    };
    KEYS.iter().position(|k| k.section == section && k.key == key)
}

/// Alpha knob filled by the alpha channel of a `#rrggbbaa` / `rgba()` color.
fn alpha_pair(key: &str) -> Option<&'static str> {
    Some(match key {
        "bar_top" => "bar_alpha",
        "side_top" => "side_alpha",
        "button_top" => "button_alpha",
        "hover_top" => "hover_alpha",
        "active_top" => "active_alpha",
        "active_border" => "active_border_alpha",
        "primary_top" => "primary_alpha",
        "outer_border" => "outer_border_alpha",
        _ => return None,
    })
}

fn cell_rgb(c: CellRgb, fallback: Rgb) -> Rgb {
    match c {
        CellRgb::Rgb(c) => c,
        _ => fallback,
    }
}

/// Color shown for a key: its value, or what `auto` resolves to.
pub fn effective_color(d: &ThemeDef, k: &KeyDef) -> Option<Rgb> {
    match (k.get)(d) {
        Val::Color(c) | Val::Opt(Some(c)) => Some(c),
        Val::Opt(None) => Some(auto_term_color(d, k.key)),
        _ => None,
    }
}

/// What an `auto` terminal key resolves to (UI palette or stock colors).
pub fn auto_term_color(d: &ThemeDef, key: &str) -> Rgb {
    let p = &d.palette;
    let fg = d.term.foreground.unwrap_or(p.text_primary);
    let bg = d.term.background.unwrap_or(p.pane_bg);
    let b = BrightColors::default();
    let m = MatchColors::default();
    let f = FocusedMatchColors::default();
    match key {
        "foreground" => p.text_primary,
        "background" => p.pane_bg,
        "color0" => p.pane_bg,
        "color1" => p.danger,
        "color2" => p.success,
        "color3" => p.warning,
        "color4" => p.accent,
        "color5" => NormalColors::default().magenta,
        "color6" => p.accent_alt,
        "color7" => p.text_primary,
        "color8" => b.black,
        "color9" => b.red,
        "color10" => b.green,
        "color11" => b.yellow,
        "color12" => b.blue,
        "color13" => b.magenta,
        "color14" => b.cyan,
        "color15" => b.white,
        "cursor" | "selection" => fg,
        "cursor_text" | "selection_text" => bg,
        "search_match" => cell_rgb(m.background, fg),
        "search_match_text" => cell_rgb(m.foreground, bg),
        "search_focused" => cell_rgb(f.background, fg),
        "search_focused_text" => cell_rgb(f.foreground, bg),
        _ => fg,
    }
}

/// All 16 effective ANSI colors of a theme.
pub fn effective_ansi(d: &ThemeDef) -> [Rgb; 16] {
    std::array::from_fn(|i| d.term.ansi[i].unwrap_or_else(|| auto_term_color(d, &format!("color{i}"))))
}

// ---------------------------------------------------------------------------------------------
// Colors
// ---------------------------------------------------------------------------------------------

/// Parse `#rgb`, `#rrggbb`, `#rrggbbaa`, `0xrrggbb`, `rgb(r, g, b)` or `rgba(r, g, b, a)`.
/// Returns the color and the alpha channel when one was given.
pub fn parse_color(s: &str) -> Result<(Rgb, Option<f32>), String> {
    let bad = || format!("invalid color \"{s}\" (use \"#rrggbb\", \"#rrggbbaa\" or \"rgba(r, g, b, a)\")");
    let t = s.trim().to_ascii_lowercase();
    if let Some(hex) = t.strip_prefix('#').or_else(|| t.strip_prefix("0x")) {
        let digits: Vec<u8> = hex
            .chars()
            .map(|c| c.to_digit(16).map(|d| d as u8))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(bad)?;
        let byte = |i: usize| digits[i] * 16 + digits[i + 1];
        return match digits.len() {
            3 => Ok((Rgb::new(digits[0] * 17, digits[1] * 17, digits[2] * 17), None)),
            6 => Ok((Rgb::new(byte(0), byte(2), byte(4)), None)),
            8 => Ok((Rgb::new(byte(0), byte(2), byte(4)), Some(byte(6) as f32 / 255.0))),
            _ => Err(bad()),
        };
    }
    let inner = t
        .strip_prefix("rgba(")
        .or_else(|| t.strip_prefix("rgb("))
        .and_then(|r| r.strip_suffix(')'))
        .ok_or_else(bad)?;
    let parts: Vec<f32> = inner
        .split(',')
        .map(|p| p.trim().trim_end_matches('%').parse::<f32>().ok())
        .collect::<Option<Vec<_>>>()
        .ok_or_else(bad)?;
    if parts.len() < 3 || parts.len() > 4 || parts.iter().any(|v| !v.is_finite() || *v < 0.0) {
        return Err(bad());
    }
    if parts[..3].iter().any(|v| *v > 255.0) {
        return Err(bad());
    }
    let ch = |v: f32| v.round() as u8;
    let alpha = parts.get(3).map(|a| if *a <= 1.0 { *a } else { (*a / 255.0).min(1.0) });
    Ok((Rgb::new(ch(parts[0]), ch(parts[1]), ch(parts[2])), alpha))
}

pub fn hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r, c.g, c.b)
}

/// Relative luminance (0 black, 1 white).
pub fn luminance(c: Rgb) -> f32 {
    (0.2126 * c.r as f32 + 0.7152 * c.g as f32 + 0.0722 * c.b as f32) / 255.0
}

/// RGB to HSV (hue in degrees).
pub fn to_hsv(c: Rgb) -> (f32, f32, f32) {
    let (r, g, b) = (c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d <= f32::EPSILON {
        0.0
    } else if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let s = if max <= f32::EPSILON { 0.0 } else { d / max };
    (h, s, max)
}

pub fn from_hsv(h: f32, s: f32, v: f32) -> Rgb {
    let h = h.rem_euclid(360.0);
    let (s, v) = (s.clamp(0.0, 1.0), v.clamp(0.0, 1.0));
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let ch = |v: f32| ((v + m) * 255.0).round().clamp(0.0, 255.0) as u8;
    Rgb::new(ch(r), ch(g), ch(b))
}

fn to_hsl(c: Rgb) -> (f32, f32, f32) {
    let (h, s_v, v) = to_hsv(c);
    let l = v * (1.0 - s_v / 2.0);
    let s = if l <= 0.0 || l >= 1.0 { 0.0 } else { (v - l) / l.min(1.0 - l) };
    (h, s, l)
}

fn from_hsl(h: f32, s: f32, l: f32) -> Rgb {
    let l = l.clamp(0.0, 1.0);
    let v = l + s.clamp(0.0, 1.0) * l.min(1.0 - l);
    let s_v = if v <= 0.0 { 0.0 } else { 2.0 * (1.0 - l / v) };
    from_hsv(h, s_v, v)
}

/// Shift HSL lightness by `d` (-1..1). Steps that round back to the same color are forced
/// one unit further so a key press always changes something.
pub fn nudge_lightness(c: Rgb, d: f32) -> Rgb {
    let (h, s, l) = to_hsl(c);
    let out = from_hsl(h, s, l + d);
    if out == c && d != 0.0 {
        let step = |x: u8| if d > 0.0 { x.saturating_add(1) } else { x.saturating_sub(1) };
        return Rgb::new(step(c.r), step(c.g), step(c.b));
    }
    out
}

pub fn nudge_hue(c: Rgb, deg: f32) -> Rgb {
    let (h, s, v) = to_hsv(c);
    from_hsv(h + deg, s, v)
}

pub fn nudge_saturation(c: Rgb, d: f32) -> Rgb {
    let (h, s, v) = to_hsv(c);
    from_hsv(h, s + d, v)
}

// ---------------------------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct Parsed {
    pub def: ThemeDef,
    /// Non-fatal notes (unknown keys, ignored alpha), each prefixed with its line.
    pub warnings: Vec<String>,
}

fn line_col(src: &str, offset: usize) -> (usize, usize) {
    let before = &src[..offset.min(src.len())];
    let line = before.matches('\n').count() + 1;
    let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line, col)
}

fn fmt_num(n: f32) -> String {
    let s = format!("{n}");
    if s.contains('.') || s.contains('e') || s.contains("inf") || s.contains("NaN") { s } else { format!("{s}.0") }
}

fn parse_value(k: &KeyDef, item: &toml_edit::Item) -> Result<(Val, Option<f32>), String> {
    match k.kind {
        Kind::Color => {
            let s = item.as_str().ok_or("expected a color in quotes, like \"#1e1e2e\"")?;
            parse_color(s).map(|(c, a)| (Val::Color(c), a))
        },
        Kind::OptColor => {
            let s = item.as_str().ok_or("expected a color in quotes, like \"#1e1e2e\", or \"auto\"")?;
            if s.trim().is_empty() || s.trim().eq_ignore_ascii_case("auto") {
                return Ok((Val::Opt(None), None));
            }
            parse_color(s).map(|(c, a)| (Val::Opt(Some(c)), a))
        },
        Kind::Num { min, max, int, .. } => {
            let n = item
                .as_float()
                .or_else(|| item.as_integer().map(|i| i as f64))
                .ok_or_else(|| format!("expected a number from {} to {}", fmt_num(min), fmt_num(max)))?
                as f32;
            if !n.is_finite() || n < min - 1e-4 || n > max + 1e-4 {
                return Err(format!("{} is out of range ({} to {})", fmt_num(n), fmt_num(min), fmt_num(max)));
            }
            Ok((Val::Num(if int { n.round() } else { n.clamp(min, max) }), None))
        },
        Kind::Bool => item.as_bool().map(|b| (Val::Bool(b), None)).ok_or_else(|| "expected true or false".into()),
        Kind::Text => {
            let s = item.as_str().ok_or("expected text in quotes")?;
            if s.chars().count() > 200 {
                return Err("text is longer than 200 characters".into());
            }
            Ok((Val::Text(s.to_string()), None))
        },
    }
}

/// Parse and validate a theme. `fallback_name` names a theme without `meta.name`, `resolve`
/// returns the theme named by `meta.base` (built-ins and user themes).
pub fn parse_theme(
    src: &str,
    fallback_name: &str,
    resolve: &dyn Fn(&str) -> Option<ThemeDef>,
) -> Result<Parsed, String> {
    if src.len() > MAX_THEME_BYTES {
        return Err("theme is larger than 256 KB".into());
    }
    let doc = toml_edit::Document::parse(src).map_err(|e| {
        let (line, col) = e.span().map_or((1, 1), |s| line_col(src, s.start));
        format!("line {line}, column {col}: {}", e.message().trim())
    })?;
    let root = doc.as_table();
    let line_of = |item: &toml_edit::Item| item.span().map_or(0, |s| line_col(src, s.start).0);
    let mut warnings = Vec::new();
    let mut errors = Vec::new();

    let mut base_name: Option<String> = None;
    let mut base_def = ThemeDef::builtin(StudioThemeId::default());
    if let Some(item) = root.get("meta").and_then(|m| m.as_table_like()).and_then(|m| m.get("base")) {
        match item.as_str().map(str::trim) {
            Some("") => {},
            Some(name) => match resolve(name) {
                Some(def) => {
                    base_def = def;
                    base_name = Some(name.to_string());
                },
                None => errors.push(format!(
                    "line {}: meta.base: unknown theme \"{name}\" (built-ins: {})",
                    line_of(item),
                    builtin_names()
                )),
            },
            None => errors.push(format!("line {}: meta.base: expected a theme name in quotes", line_of(item))),
        }
    }

    let mut def = base_def.clone();
    def.name = fallback_name.to_string();
    def.author.clear();
    def.version = "1.0".into();
    def.description.clear();
    def.base = base_name;

    let mut set: HashSet<usize> = HashSet::new();
    let mut alphas: Vec<(&'static str, f32)> = Vec::new();
    for (section, item) in root.iter() {
        let Some(table) = item.as_table_like() else {
            warnings.push(format!(
                "line {}: top-level key \"{section}\" ignored (keys go under [meta], [ui], [window], [terminal] or [font])",
                line_of(item)
            ));
            continue;
        };
        if !SECTIONS.contains(&section) {
            warnings.push(format!("line {}: unknown section [{section}] ignored", line_of(item)));
            continue;
        }
        for (key, value) in table.iter() {
            let line = line_of(value);
            let Some(idx) = find_key(section, key) else {
                let hint = SECTIONS
                    .iter()
                    .find(|s| **s != section && find_key(s, key).is_some())
                    .map(|s| format!(" (did you mean [{s}] {key}?)"))
                    .unwrap_or_default();
                warnings.push(format!("line {line}: unknown key {section}.{key} ignored{hint}"));
                continue;
            };
            let k = &KEYS[idx];
            if k.section == "meta" && k.key == "base" {
                continue;
            }
            match parse_value(k, value) {
                Ok((v, alpha)) => {
                    (k.set)(&mut def, v);
                    set.insert(idx);
                    if let Some(a) = alpha {
                        match alpha_pair(k.key) {
                            Some(ak) => alphas.push((ak, a)),
                            None if a < 0.999 => warnings.push(format!(
                                "line {line}: {section}.{key}: alpha channel ignored (this color is drawn opaque)"
                            )),
                            None => {},
                        }
                    }
                },
                Err(e) => errors.push(format!("line {line}: {section}.{key}: {e}")),
            }
        }
    }
    if !errors.is_empty() {
        let more = errors.len().saturating_sub(8);
        errors.truncate(8);
        if more > 0 {
            errors.push(format!("... and {more} more"));
        }
        return Err(errors.join("\n"));
    }

    let was_set = |section: &str, key: &str| find_key(section, key).is_some_and(|i| set.contains(&i));
    for (ak, a) in alphas {
        if let Some(i) = find_key("ui", ak).filter(|i| !set.contains(i)) {
            (KEYS[i].set)(&mut def, Val::Num(a));
        }
    }
    // A theme that only changes the accent also moves the focus border when the base ties
    // them together (like the Accent setting does).
    if was_set("ui", "accent")
        && !was_set("ui", "border_focus")
        && base_def.palette.border_focus == base_def.palette.accent
    {
        def.palette.border_focus = def.palette.accent;
    }
    if !was_set("ui", "is_light") && was_set("ui", "pane_bg") {
        def.palette.is_light = luminance(def.palette.pane_bg) > 0.5;
    }
    if def.name.trim().is_empty() {
        def.name = fallback_name.to_string();
    }
    def.name = def.name.trim().to_string();
    def.root = base_def.root;
    def.rev = next_rev();
    Ok(Parsed { def, warnings })
}

/// Resolver over built-ins only.
pub fn resolve_builtin(name: &str) -> Option<ThemeDef> {
    builtin_by_name(name).map(ThemeDef::builtin)
}

/// Resolver over built-ins and the loaded user themes.
pub fn resolve_any(name: &str) -> Option<ThemeDef> {
    resolve_builtin(name).or_else(|| lookup(name).map(|e| (*e.def).clone()))
}

// ---------------------------------------------------------------------------------------------
// Writing and sharing
// ---------------------------------------------------------------------------------------------

fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn fmt_val(k: &KeyDef, v: &Val) -> String {
    match v {
        Val::Color(c) | Val::Opt(Some(c)) => quote(&hex(*c)),
        Val::Opt(None) => quote("auto"),
        Val::Num(n) => match k.kind {
            Kind::Num { int: true, .. } => format!("{}", n.round() as i64),
            _ => fmt_num(*n),
        },
        Val::Bool(b) => b.to_string(),
        Val::Text(s) => quote(s),
    }
}

const FILE_HEADER: &str = "\
# jcode+ theme. Edit any value and save: jcode+ reloads it when the window regains focus.
# Colors: \"#rrggbb\", \"#rrggbbaa\" or \"rgba(r, g, b, a)\". Remove a key to inherit it from
# `base`. Terminal colors set to \"auto\" follow the UI palette (or your own config).
";

/// Serialize a theme. `compact` writes only the keys that differ from its built-in root
/// (share codes), otherwise every value with group comments.
pub fn to_toml(def: &ThemeDef, compact: bool) -> String {
    let base = compact.then(|| ThemeDef::builtin(def.root));
    let mut out = String::new();
    if !compact {
        out.push_str(FILE_HEADER);
        out.push('\n');
    }
    out.push_str("[meta]\n");
    out.push_str(&format!("name = {}\n", quote(&def.name)));
    for (key, val) in [("author", &def.author), ("version", &def.version), ("description", &def.description)] {
        if !val.is_empty() {
            out.push_str(&format!("{key} = {}\n", quote(val)));
        }
    }
    let base_name = if compact { Some(def.root.name().to_string()) } else { def.base.clone() };
    out.push_str(&format!("base = {}\n", quote(&base_name.unwrap_or_else(|| def.root.name().into()))));

    let mut section = "meta";
    let mut group = "";
    for k in KEYS.iter().filter(|k| k.section != "meta") {
        let v = (k.get)(def);
        let emit = match &base {
            Some(b) => (k.get)(b) != v,
            None => match &v {
                // Written explicitly so `auto` overrides a base theme's color on reload.
                Val::Opt(None) => true,
                Val::Text(s) => !s.is_empty(),
                Val::Num(n) => !(k.section == "font" && *n <= 0.0),
                _ => true,
            },
        };
        if !emit {
            continue;
        }
        if k.section != section {
            section = k.section;
            group = "";
            out.push_str(&format!("\n[{section}]\n"));
        }
        if !compact && k.group != group {
            group = k.group;
            out.push_str(&format!("# {group}\n"));
        }
        out.push_str(&format!("{} = {}\n", k.key, fmt_val(k, &v)));
    }
    out
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
        out.push(B64[(n >> 18 & 63) as usize] as char);
        out.push(B64[(n >> 12 & 63) as usize] as char);
        out.push(if chunk.len() > 1 { B64[(n >> 6 & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { B64[(n & 63) as usize] as char } else { '=' });
    }
    out
}

/// Decode standard or URL-safe base64 (whitespace ignored).
pub fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut buf, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b' ' | b'\n' | b'\r' | b'\t' => continue,
            _ => return None,
        };
        buf = (buf << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// One-line share code: `jcode-theme:` + base64 of the compact TOML.
pub fn share_string(def: &ThemeDef) -> String {
    format!("{SHARE_PREFIX}{}", b64_encode(to_toml(def, true).as_bytes()))
}

/// TOML inside a share code found anywhere in `text` (e.g. a pasted chat message).
pub fn decode_share(text: &str) -> Result<String, String> {
    let at = text.find(SHARE_PREFIX).ok_or("no jcode-theme: share code found")?;
    let payload: String = text[at + SHARE_PREFIX.len()..]
        .chars()
        .skip_while(|c| c.is_whitespace())
        .take_while(|c| c.is_ascii_alphanumeric() || "+/=-_".contains(*c))
        .collect();
    if payload.is_empty() || payload.len() > MAX_THEME_BYTES * 2 {
        return Err("share code is empty or too long".into());
    }
    let bytes = b64_decode(&payload).ok_or("share code is damaged (invalid base64)")?;
    String::from_utf8(bytes).map_err(|_| "share code is damaged (not UTF-8 text)".into())
}

/// Parse a pasted theme: a share code or raw TOML.
pub fn import_text(text: &str) -> Result<Parsed, String> {
    let toml = if text.contains(SHARE_PREFIX) {
        decode_share(text)?
    } else if text.contains('[') && text.contains('=') {
        text.to_string()
    } else {
        return Err("no theme found (expected a jcode-theme: share code or theme TOML)".into());
    };
    parse_theme(&toml, "Imported theme", &resolve_any)
}

// ---------------------------------------------------------------------------------------------
// Naming
// ---------------------------------------------------------------------------------------------

/// `want`, or `want (2)`, `want (3)`, ... until `taken` says no.
pub fn unique_name(want: &str, taken: &dyn Fn(&str) -> bool) -> String {
    let want = want.trim();
    let want = if want.is_empty() { "Untitled theme" } else { want };
    if !taken(want) {
        return want.to_string();
    }
    let stem = match want.rsplit_once(" (") {
        Some((s, n)) if n.strip_suffix(')').is_some_and(|n| n.parse::<u32>().is_ok()) => s,
        _ => want,
    };
    (2..10_000).map(|n| format!("{stem} ({n})")).find(|c| !taken(c)).unwrap_or_else(|| format!("{stem} ({})", next_rev()))
}

/// File-name slug for a theme name.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-');
    let out: String = out.chars().take(48).collect();
    if out.is_empty() { "theme".into() } else { out }
}

// ---------------------------------------------------------------------------------------------
// Store
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    Builtin(StudioThemeId),
    User(PathBuf),
}

#[derive(Clone, Debug)]
pub struct ThemeEntry {
    pub name: String,
    pub def: Arc<ThemeDef>,
    pub source: Source,
    pub warnings: Vec<String>,
    /// Set when the file failed to parse (listed, but cannot be applied).
    pub error: Option<String>,
}

impl ThemeEntry {
    pub fn is_builtin(&self) -> bool {
        matches!(self.source, Source::Builtin(_))
    }

    pub fn path(&self) -> Option<&Path> {
        match &self.source {
            Source::User(p) => Some(p),
            Source::Builtin(_) => None,
        }
    }
}

type Stamp = (PathBuf, Option<SystemTime>, u64);

#[derive(Default)]
struct Store {
    user: Vec<ThemeEntry>,
    stamps: Vec<Stamp>,
    all: Option<Arc<Vec<ThemeEntry>>>,
    scanned: bool,
    scanning: bool,
}

static STORE: OnceLock<Mutex<Store>> = OnceLock::new();
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn store() -> MutexGuard<'static, Store> {
    STORE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// User themes folder.
pub fn themes_dir() -> Option<PathBuf> {
    studio_config_dir().map(|d| d.join("themes"))
}

/// Bumps whenever the user theme list changes.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

fn builtin_entries() -> Vec<ThemeEntry> {
    StudioThemeId::ALL
        .into_iter()
        .map(|id| ThemeEntry {
            name: id.name().to_string(),
            def: Arc::new(ThemeDef::builtin(id)),
            source: Source::Builtin(id),
            warnings: Vec::new(),
            error: None,
        })
        .collect()
}

/// Built-ins (in preset order) followed by user themes (by name). Never touches the disk.
pub fn entries() -> Arc<Vec<ThemeEntry>> {
    let mut s = store();
    if let Some(all) = &s.all {
        return all.clone();
    }
    let mut all = builtin_entries();
    let mut user = s.user.clone();
    user.sort_by_key(|e| e.name.to_lowercase());
    all.extend(user);
    let all = Arc::new(all);
    s.all = Some(all.clone());
    all
}

/// Loaded, valid theme by name (case-insensitive).
pub fn lookup(name: &str) -> Option<ThemeEntry> {
    entries().iter().find(|e| e.error.is_none() && e.name.eq_ignore_ascii_case(name.trim())).cloned()
}

/// Whether a theme (built-in or user, other than the file at `except`) uses `name`.
pub fn name_taken(name: &str, except: Option<&Path>) -> bool {
    let name = name.trim();
    entries().iter().any(|e| e.name.eq_ignore_ascii_case(name) && (except.is_none() || e.path() != except))
}

fn is_theme_file(p: &Path) -> bool {
    p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case("toml"))
}

fn stat_dir(dir: &Path) -> Vec<Stamp> {
    let Ok(rd) = fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<Stamp> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| is_theme_file(p))
        .take(500)
        .map(|p| {
            let meta = p.metadata().ok();
            let mtime = meta.as_ref().and_then(|m| m.modified().ok());
            let len = meta.map_or(0, |m| m.len());
            (p, mtime, len)
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn quick_name(src: &str) -> Option<String> {
    let doc = toml_edit::Document::parse(src).ok()?;
    let name = doc.as_table().get("meta")?.get("name")?.as_str()?.trim().to_string();
    (!name.is_empty()).then_some(name)
}

fn file_stem_name(p: &Path) -> String {
    let file = p.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = file.strip_suffix(EXT).or_else(|| file.strip_suffix(".toml")).unwrap_or(&file);
    stem.replace(['-', '_'], " ")
}

struct Resolver<'a> {
    files: &'a [(PathBuf, String)],
    names: &'a [String],
    memo: RefCell<HashMap<usize, Result<Parsed, String>>>,
}

impl Resolver<'_> {
    fn parse(&self, i: usize, depth: usize) -> Result<Parsed, String> {
        if let Some(r) = self.memo.borrow().get(&i) {
            return r.clone();
        }
        if depth > 8 {
            return Err("base chain is circular or deeper than 8 themes".into());
        }
        let r = parse_theme(&self.files[i].1, &self.names[i], &|b| self.resolve(b, i, depth));
        self.memo.borrow_mut().insert(i, r.clone());
        r
    }

    fn resolve(&self, name: &str, from: usize, depth: usize) -> Option<ThemeDef> {
        if let Some(id) = builtin_by_name(name) {
            return Some(ThemeDef::builtin(id));
        }
        let j = self.names.iter().position(|n| n.eq_ignore_ascii_case(name.trim()))?;
        if j == from {
            return None;
        }
        self.parse(j, depth + 1).ok().map(|p| p.def)
    }
}

/// Read and parse every theme file in `dir`. Entries whose values did not change keep their
/// previous `Arc` (and revision), so windows do not re-apply unchanged themes.
pub fn scan_dir_at(dir: &Path, prev: &[ThemeEntry]) -> Vec<ThemeEntry> {
    let mut files = Vec::new();
    let mut out = Vec::new();
    for (path, _, len) in stat_dir(dir) {
        if len as usize > MAX_THEME_BYTES {
            out.push(error_entry(&path, file_stem_name(&path), "file is larger than 256 KB".into()));
            continue;
        }
        match fs::read_to_string(&path) {
            Ok(src) => files.push((path, src)),
            Err(e) => out.push(error_entry(&path, file_stem_name(&path), format!("cannot read file: {e}"))),
        }
    }
    let names: Vec<String> =
        files.iter().map(|(p, src)| quick_name(src).unwrap_or_else(|| file_stem_name(p))).collect();
    let res = Resolver { files: &files, names: &names, memo: RefCell::new(HashMap::new()) };
    let mut seen: HashSet<String> = StudioThemeId::ALL.iter().map(|t| t.name().to_lowercase()).collect();
    for (i, (path, _)) in files.iter().enumerate() {
        match res.parse(i, 0) {
            Ok(Parsed { mut def, mut warnings }) => {
                if seen.contains(&def.name.to_lowercase()) {
                    let new = unique_name(&def.name, &|n| seen.contains(&n.to_lowercase()));
                    warnings.push(format!("name \"{}\" is already used, listed as \"{new}\"", def.name));
                    def.name = new;
                }
                seen.insert(def.name.to_lowercase());
                let def = match prev.iter().find(|e| e.path() == Some(path.as_path())) {
                    Some(old) if old.def.same_values(&def) => old.def.clone(),
                    _ => Arc::new(def),
                };
                out.push(ThemeEntry {
                    name: def.name.clone(),
                    def,
                    source: Source::User(path.clone()),
                    warnings,
                    error: None,
                });
            },
            Err(e) => out.push(error_entry(path, names[i].clone(), e)),
        }
    }
    out
}

fn error_entry(path: &Path, name: String, error: String) -> ThemeEntry {
    let mut def = ThemeDef::builtin(StudioThemeId::default());
    def.name = name.clone();
    ThemeEntry { name, def: Arc::new(def), source: Source::User(path.to_path_buf()), warnings: Vec::new(), error: Some(error) }
}

/// Re-scan the themes folder if any file changed (cheap mtime/size check first).
fn do_scan(force: bool) -> bool {
    let Some(dir) = themes_dir() else { return false };
    let stamps = stat_dir(&dir);
    let prev = {
        let s = store();
        if !force && s.scanned && s.stamps == stamps {
            return false;
        }
        s.user.clone()
    };
    let user = scan_dir_at(&dir, &prev);
    let mut s = store();
    s.user = user;
    s.stamps = stamps;
    s.scanned = true;
    s.all = None;
    GENERATION.fetch_add(1, Ordering::Relaxed);
    true
}

/// Load the user themes once (blocking; explicit actions and startup only).
pub fn ensure_scanned() {
    if !store().scanned {
        do_scan(true);
    }
}

/// Blocking re-scan (explicit actions). Returns true when the list changed.
pub fn rescan_blocking() -> bool {
    do_scan(false)
}

/// Background re-scan (window focus). `on_change` runs on the scan thread when it changed.
pub fn rescan_async(on_change: impl FnOnce() + Send + 'static) {
    {
        let mut s = store();
        if s.scanning {
            return;
        }
        s.scanning = true;
    }
    let spawned = std::thread::Builder::new().name("jcode-theme-scan".into()).spawn(move || {
        let changed = do_scan(false);
        store().scanning = false;
        if changed {
            on_change();
        }
    });
    if spawned.is_err() {
        store().scanning = false;
    }
}

/// Write a user theme (full TOML) to `path`, or to a new unique file in the themes folder.
pub fn save_user_theme(def: &ThemeDef, path: Option<&Path>) -> Result<PathBuf, String> {
    let path = match path {
        Some(p) => p.to_path_buf(),
        None => {
            let dir = themes_dir().ok_or("no config directory found")?;
            fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
            let base = slug(&def.name);
            (1..1000)
                .map(|n| if n == 1 { dir.join(format!("{base}{EXT}")) } else { dir.join(format!("{base}-{n}{EXT}")) })
                .find(|p| !p.exists())
                .ok_or("too many theme files with this name")?
        },
    };
    fs::write(&path, to_toml(def, false)).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    do_scan(true);
    Ok(path)
}

/// Add an imported theme to the store, suffixing its name on collisions.
pub fn install(mut def: ThemeDef) -> Result<ThemeEntry, String> {
    ensure_scanned();
    def.name = unique_name(&def.name, &|n| name_taken(n, None));
    def.bump();
    let path = save_user_theme(&def, None)?;
    entries()
        .iter()
        .find(|e| e.path() == Some(path.as_path()))
        .cloned()
        .ok_or_else(|| "theme was saved but could not be reloaded".into())
}

pub fn delete_user_theme(path: &Path) -> Result<(), String> {
    fs::remove_file(path).map_err(|e| format!("cannot delete {}: {e}", path.display()))?;
    do_scan(true);
    Ok(())
}

/// Rename a user theme (meta.name and file name). Returns the renamed entry.
pub fn rename_user_theme(path: &Path, new_name: &str) -> Result<ThemeEntry, String> {
    let new_name = new_name.trim();
    if new_name.is_empty() {
        return Err("name cannot be empty".into());
    }
    if name_taken(new_name, Some(path)) {
        return Err(format!("\"{new_name}\" is already used by another theme"));
    }
    let entry = entries().iter().find(|e| e.path() == Some(path)).cloned().ok_or("theme not found")?;
    let mut def = (*entry.def).clone();
    def.name = new_name.to_string();
    def.bump();
    let dir = path.parent().ok_or("bad theme path")?;
    let target = dir.join(format!("{}{EXT}", slug(new_name)));
    let target = if target != path && target.exists() { path.to_path_buf() } else { target };
    fs::write(&target, to_toml(&def, false)).map_err(|e| format!("cannot write {}: {e}", target.display()))?;
    if target != path {
        let _ = fs::remove_file(path);
    }
    do_scan(true);
    entries().iter().find(|e| e.path() == Some(target.as_path())).cloned().ok_or_else(|| "renamed theme not found".into())
}

/// Resolve the profile's custom theme name into a definition (startup: one blocking scan).
pub fn attach(profile: &mut StudioProfile) {
    let Some(name) = profile.theme_name.clone() else { return };
    if let Some(id) = builtin_by_name(&name) {
        profile.theme = id;
        profile.theme_name = None;
        return;
    }
    ensure_scanned();
    if let Some(e) = lookup(&name) {
        profile.theme = e.def.root;
        profile.custom = ActiveTheme(Some(e.def));
    }
}

// ---------------------------------------------------------------------------------------------
// Applying terminal colors
// ---------------------------------------------------------------------------------------------

/// Values written by themes into the window config. A theme that leaves a slot `auto`
/// resets it to stock only when the current value came from a theme, so the user's own
/// alacritty colors survive theme switches.
static OWNED: OnceLock<Mutex<HashSet<(u8, u32)>>> = OnceLock::new();
static OWNED_FONTS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn owned() -> MutexGuard<'static, HashSet<(u8, u32)>> {
    OWNED.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn enc_rgb(c: Rgb) -> u32 {
    ((c.r as u32) << 16) | ((c.g as u32) << 8) | c.b as u32
}

fn enc_cell(c: CellRgb) -> u32 {
    match c {
        CellRgb::Rgb(c) => enc_rgb(c),
        CellRgb::CellForeground => 1 << 24,
        CellRgb::CellBackground => 2 << 24,
    }
}

fn slot_rgb(id: u8, field: &mut Rgb, value: Option<Rgb>, stock: Rgb) {
    match value {
        Some(v) => {
            owned().insert((id, enc_rgb(v)));
            *field = v;
        },
        None => {
            if owned().contains(&(id, enc_rgb(*field))) {
                *field = stock;
            }
        },
    }
}

fn slot_cell(id: u8, field: &mut CellRgb, value: Option<Rgb>, stock: CellRgb) {
    match value {
        Some(v) => {
            owned().insert((id, enc_rgb(v)));
            *field = CellRgb::Rgb(v);
        },
        None => {
            if owned().contains(&(id, enc_cell(*field))) {
                *field = stock;
            }
        },
    }
}

/// Map a palette + terminal colors into the window config.
pub fn apply_terminal(pal: &StudioPalette, t: &TermColors, config: &mut UiConfig) {
    let c = &mut config.colors;
    c.primary.background = t.background.unwrap_or(pal.pane_bg);
    c.primary.foreground = t.foreground.unwrap_or(pal.text_primary);
    let n = &mut c.normal;
    n.black = t.ansi[0].unwrap_or(pal.pane_bg);
    n.red = t.ansi[1].unwrap_or(pal.danger);
    n.green = t.ansi[2].unwrap_or(pal.success);
    n.yellow = t.ansi[3].unwrap_or(pal.warning);
    n.blue = t.ansi[4].unwrap_or(pal.accent);
    n.cyan = t.ansi[6].unwrap_or(pal.accent_alt);
    n.white = t.ansi[7].unwrap_or(pal.text_primary);
    slot_rgb(5, &mut n.magenta, t.ansi[5], NormalColors::default().magenta);

    let stock = BrightColors::default();
    let b = &mut c.bright;
    let fields = [
        (&mut b.black, stock.black),
        (&mut b.red, stock.red),
        (&mut b.green, stock.green),
        (&mut b.yellow, stock.yellow),
        (&mut b.blue, stock.blue),
        (&mut b.magenta, stock.magenta),
        (&mut b.cyan, stock.cyan),
        (&mut b.white, stock.white),
    ];
    for (i, (field, stock)) in fields.into_iter().enumerate() {
        slot_rgb(8 + i as u8, field, t.ansi[8 + i], stock);
    }

    slot_cell(20, &mut c.cursor.foreground, t.cursor_text, CellRgb::CellBackground);
    slot_cell(21, &mut c.cursor.background, t.cursor, CellRgb::CellForeground);
    slot_cell(22, &mut c.selection.foreground, t.selection_text, CellRgb::CellBackground);
    slot_cell(23, &mut c.selection.background, t.selection, CellRgb::CellForeground);
    let (m, f) = (MatchColors::default(), FocusedMatchColors::default());
    slot_cell(24, &mut c.search.matches.foreground, t.search_match_text, m.foreground);
    slot_cell(25, &mut c.search.matches.background, t.search_match, m.background);
    slot_cell(26, &mut c.search.focused_match.foreground, t.search_focused_text, f.foreground);
    slot_cell(27, &mut c.search.focused_match.background, t.search_focused, f.background);
}

/// Originals of looked-at slots that came from the user's config or stock defaults, keyed by
/// (slot id, transformed color), so switching the look back restores them exactly.
fn look_src() -> MutexGuard<'static, HashMap<(u8, u32), Rgb>> {
    static SRC: OnceLock<Mutex<HashMap<(u8, u32), Rgb>>> = OnceLock::new();
    SRC.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Slots `apply_terminal` leaves to the user's config when the theme has no value:
/// (slot id, field, stock default).
fn config_slots(config: &mut UiConfig) -> [(u8, &mut Rgb, Rgb); 9] {
    let (n, s) = (NormalColors::default(), BrightColors::default());
    let c = &mut config.colors;
    let b = &mut c.bright;
    [
        (5, &mut c.normal.magenta, n.magenta),
        (8, &mut b.black, s.black),
        (9, &mut b.red, s.red),
        (10, &mut b.green, s.green),
        (11, &mut b.yellow, s.yellow),
        (12, &mut b.blue, s.blue),
        (13, &mut b.magenta, s.magenta),
        (14, &mut b.cyan, s.cyan),
        (15, &mut b.white, s.white),
    ]
}

/// `apply_terminal` with an optional look transform (Settings "Terminal Look") over the
/// fully resolved foreground, background and 16 ANSI colors. `None` is the plain mapping.
pub fn apply_terminal_look(
    pal: &StudioPalette,
    t: &TermColors,
    config: &mut UiConfig,
    look: Option<&dyn Fn(&mut TermColors)>,
) {
    // Undo the previous look on config-owned slots first.
    {
        let src = look_src();
        for (id, field, _) in config_slots(config) {
            if let Some(orig) = src.get(&(id, enc_rgb(*field))) {
                *field = *orig;
            }
        }
    }
    let Some(look) = look else { return apply_terminal(pal, t, config) };

    let mut r = *t;
    r.background.get_or_insert(pal.pane_bg);
    r.foreground.get_or_insert(pal.text_primary);
    let from_pal =
        [pal.pane_bg, pal.danger, pal.success, pal.warning, pal.accent, pal.pane_bg, pal.accent_alt, pal.text_primary];
    for (i, c) in from_pal.into_iter().enumerate() {
        if i != 5 {
            r.ansi[i].get_or_insert(c);
        }
    }
    let mut from_cfg = [false; 16];
    {
        let owned = owned();
        for (id, field, stock) in config_slots(config) {
            let i = id as usize;
            if r.ansi[i].is_none() {
                let v = if owned.contains(&(id, enc_rgb(*field))) { stock } else { *field };
                r.ansi[i] = Some(v);
                from_cfg[i] = true;
            }
        }
    }
    let before = r;
    look(&mut r);
    {
        let mut src = look_src();
        for i in (0..16).filter(|i| from_cfg[*i]) {
            if let (Some(orig), Some(new)) = (before.ansi[i], r.ansi[i]) {
                src.insert((i as u8, enc_rgb(new)), orig);
            }
        }
    }
    apply_terminal(pal, &r, config);
}

/// Apply (or undo) a theme's suggested font family.
pub fn apply_font(family: Option<&str>, config: &mut UiConfig) {
    let mut fonts = OWNED_FONTS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    match family {
        Some(f) => {
            fonts.insert(f.to_string());
            if config.font.normal().family != f {
                config.font = config.font.clone().with_family(f);
            }
        },
        None => {
            if fonts.contains(&config.font.normal().family) {
                let stock = crate::config::font::FontDescription::default().family;
                config.font = config.font.clone().with_family(&stock);
            }
        },
    }
}

// ---------------------------------------------------------------------------------------------
// Native file dialogs, clipboard, folder
// ---------------------------------------------------------------------------------------------

/// Open (or save, with overwrite prompt) a theme file on a background thread.
pub fn pick_file_async(
    save: bool,
    title: String,
    file_name: Option<String>,
    on_done: impl FnOnce() + Send + 'static,
) -> PickSlot {
    let slot: PickSlot = Arc::new(Mutex::new(None));
    let out = slot.clone();
    #[cfg(windows)]
    let owner = win_dialog::foreground_own_window();
    #[cfg(not(windows))]
    let owner = 0isize;
    let start = themes_dir();
    let spawned = std::thread::Builder::new().name("jcode-theme-dialog".into()).spawn(move || {
        let picked = pick_file_blocking(save, &title, start.as_deref(), file_name.as_deref(), owner);
        if let Ok(mut s) = out.lock() {
            *s = Some(picked);
        }
        on_done();
    });
    if spawned.is_err() {
        if let Ok(mut s) = slot.lock() {
            *s = Some(None);
        }
    }
    slot
}

#[cfg(windows)]
fn pick_file_blocking(
    save: bool,
    title: &str,
    start: Option<&Path>,
    file_name: Option<&str>,
    owner: isize,
) -> Option<PathBuf> {
    win_dialog::pick(save, title, start, file_name, owner)
}

#[cfg(not(windows))]
fn pick_file_blocking(
    save: bool,
    title: &str,
    start: Option<&Path>,
    file_name: Option<&str>,
    _owner: isize,
) -> Option<PathBuf> {
    let start = start.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    let mut args = vec!["--file-selection".to_string(), format!("--title={title}")];
    if save {
        args.push("--save".into());
        args.push("--confirm-overwrite".into());
    }
    args.push(format!("--filename={start}/{}", file_name.unwrap_or("")));
    let out = std::process::Command::new("zenity").args(&args).output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !s.is_empty()).then(|| PathBuf::from(s))
}

/// Current clipboard text (explicit paste only).
pub fn clipboard_text() -> Option<String> {
    use copypasta::{ClipboardContext, ClipboardProvider};
    ClipboardContext::new().ok()?.get_contents().ok()
}

/// Open the themes folder in the system file manager (created if missing).
pub fn open_themes_folder() -> Result<PathBuf, String> {
    let dir = themes_dir().ok_or("no config directory found")?;
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let opener = if cfg!(windows) {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    std::process::Command::new(opener).arg(&dir).spawn().map_err(|e| e.to_string())?;
    Ok(dir)
}

#[cfg(windows)]
mod win_dialog {
    //! Raw-COM `IFileOpenDialog` / `IFileSaveDialog` wrapper over windows-sys.

    use std::ffi::c_void;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
        CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{
        FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST,
        FileOpenDialog, FileSaveDialog, SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    };
    use windows_sys::core::{GUID, HRESULT, PCWSTR, PWSTR};

    const IID_IFILEOPENDIALOG: GUID = GUID::from_u128(0xd57c7288_d4ad_4768_be02_9d969532d960);
    const IID_IFILESAVEDIALOG: GUID = GUID::from_u128(0x84bccd23_5fde_4cdb_aea4_af64b83d78ab);
    const IID_ISHELLITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);

    type Fp = usize;

    #[repr(C)]
    struct FilterSpec {
        name: PCWSTR,
        spec: PCWSTR,
    }

    #[repr(C)]
    struct IUnknownVtbl {
        _query_interface: Fp,
        _add_ref: Fp,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    /// `IFileDialog` vtable prefix (shared by the open and save dialogs).
    #[repr(C)]
    struct FileDialogVtbl {
        base: IUnknownVtbl,
        show: unsafe extern "system" fn(*mut c_void, HWND) -> HRESULT,
        set_file_types: unsafe extern "system" fn(*mut c_void, u32, *const FilterSpec) -> HRESULT,
        _set_file_type_index: Fp,
        _get_file_type_index: Fp,
        _advise: Fp,
        _unadvise: Fp,
        set_options: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
        get_options: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
        _set_default_folder: Fp,
        set_folder: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HRESULT,
        _get_folder: Fp,
        _get_current_selection: Fp,
        set_file_name: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
        _get_file_name: Fp,
        set_title: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
        _set_ok_button_label: Fp,
        _set_file_name_label: Fp,
        get_result: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
        _add_place: Fp,
        set_default_extension: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
    }

    #[repr(C)]
    struct ShellItemVtbl {
        base: IUnknownVtbl,
        _bind_to_handler: Fp,
        _get_parent: Fp,
        get_display_name: unsafe extern "system" fn(*mut c_void, i32, *mut PWSTR) -> HRESULT,
    }

    unsafe fn vtbl<T>(obj: *mut c_void) -> &'static T {
        unsafe { &**(obj as *const *const T) }
    }

    unsafe fn release(obj: *mut c_void) {
        if !obj.is_null() {
            unsafe { (vtbl::<IUnknownVtbl>(obj).release)(obj) };
        }
    }

    fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    /// Foreground HWND if it belongs to this process (dialog owner, centered on its monitor).
    pub fn foreground_own_window() -> isize {
        use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
        unsafe {
            let hwnd = GetForegroundWindow();
            if hwnd.is_null() {
                return 0;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &mut pid);
            if pid == std::process::id() { hwnd as isize } else { 0 }
        }
    }

    pub fn pick(save: bool, title: &str, start: Option<&Path>, file_name: Option<&str>, owner: isize) -> Option<PathBuf> {
        unsafe {
            let hr = CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
            let com_ok = hr >= 0;
            let result = pick_inner(save, title, start, file_name, owner);
            if com_ok {
                CoUninitialize();
            }
            result
        }
    }

    unsafe fn pick_inner(
        save: bool,
        title: &str,
        start: Option<&Path>,
        file_name: Option<&str>,
        owner: isize,
    ) -> Option<PathBuf> {
        unsafe {
            let mut dialog: *mut c_void = null_mut();
            let (clsid, iid) =
                if save { (&FileSaveDialog, &IID_IFILESAVEDIALOG) } else { (&FileOpenDialog, &IID_IFILEOPENDIALOG) };
            let hr = CoCreateInstance(clsid, null_mut(), CLSCTX_INPROC_SERVER, iid, &mut dialog);
            if hr < 0 || dialog.is_null() {
                return None;
            }
            let fd = vtbl::<FileDialogVtbl>(dialog);

            let mut opts = 0u32;
            (fd.get_options)(dialog, &mut opts);
            let extra = if save { FOS_OVERWRITEPROMPT } else { FOS_FILEMUSTEXIST };
            (fd.set_options)(dialog, opts | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | extra);
            let title_w = wide(std::ffi::OsStr::new(title));
            (fd.set_title)(dialog, title_w.as_ptr());

            let n1 = wide(std::ffi::OsStr::new("jcode+ theme (*.jcode-theme.toml)"));
            let s1 = wide(std::ffi::OsStr::new("*.jcode-theme.toml;*.toml"));
            let n2 = wide(std::ffi::OsStr::new("All files (*.*)"));
            let s2 = wide(std::ffi::OsStr::new("*.*"));
            let specs = [FilterSpec { name: n1.as_ptr(), spec: s1.as_ptr() }, FilterSpec { name: n2.as_ptr(), spec: s2.as_ptr() }];
            (fd.set_file_types)(dialog, specs.len() as u32, specs.as_ptr());
            let ext = wide(std::ffi::OsStr::new("toml"));
            (fd.set_default_extension)(dialog, ext.as_ptr());
            if let Some(name) = file_name {
                let name_w = wide(std::ffi::OsStr::new(name));
                (fd.set_file_name)(dialog, name_w.as_ptr());
            }

            if let Some(dir) = start.filter(|d| d.is_dir()) {
                let dir_w = wide(dir.as_os_str());
                let mut item: *mut c_void = null_mut();
                if SHCreateItemFromParsingName(dir_w.as_ptr(), null_mut(), &IID_ISHELLITEM, &mut item) >= 0
                    && !item.is_null()
                {
                    (fd.set_folder)(dialog, item);
                    release(item);
                }
            }

            let mut picked = None;
            if (fd.show)(dialog, owner as HWND) >= 0 {
                let mut item: *mut c_void = null_mut();
                if (fd.get_result)(dialog, &mut item) >= 0 && !item.is_null() {
                    let si = vtbl::<ShellItemVtbl>(item);
                    let mut name: PWSTR = null_mut();
                    if (si.get_display_name)(item, SIGDN_FILESYSPATH, &mut name) >= 0 && !name.is_null() {
                        let mut len = 0usize;
                        while *name.add(len) != 0 {
                            len += 1;
                        }
                        let slice = std::slice::from_raw_parts(name, len);
                        picked = Some(PathBuf::from(std::ffi::OsString::from_wide(slice)));
                        CoTaskMemFree(name as *const c_void);
                    }
                    release(item);
                }
            }
            release(dialog);
            picked
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(src: &str) -> Result<Parsed, String> {
        parse_theme(src, "Test", &resolve_builtin)
    }

    #[test]
    fn three_line_theme_inherits_base() {
        let p = parse("[meta]\nbase = \"Onyx Black\"\n[ui]\naccent = \"#ff00aa\"\n").unwrap();
        let onyx = ThemeDef::builtin(StudioThemeId::OnyxBlack);
        assert_eq!(p.def.palette.accent, Rgb::new(0xff, 0x00, 0xaa));
        assert_eq!(p.def.palette.pane_bg, onyx.palette.pane_bg);
        assert_eq!(p.def.root, StudioThemeId::OnyxBlack);
        assert_eq!(p.def.name, "Test");
        assert!(p.warnings.is_empty());
        // No base: T3 Code, and an accent-only theme also moves the tied focus border.
        let p = parse("[ui]\naccent = \"#112233\"").unwrap();
        assert_eq!(p.def.root, StudioThemeId::T3Code);
        assert_eq!(p.def.palette.border_focus, ThemeDef::builtin(StudioThemeId::T3Code).palette.border_focus);
        let p = parse("[meta]\nbase = \"T3 Obsidian\"\n[ui]\naccent = \"#112233\"").unwrap();
        assert_eq!(p.def.palette.border_focus, Rgb::new(0x11, 0x22, 0x33));
    }

    #[test]
    fn colors_accept_all_forms() {
        assert_eq!(parse_color("#abc").unwrap(), (Rgb::new(0xaa, 0xbb, 0xcc), None));
        assert_eq!(parse_color("#A0B1C2").unwrap().0, Rgb::new(0xa0, 0xb1, 0xc2));
        let (c, a) = parse_color("#10203080").unwrap();
        assert_eq!(c, Rgb::new(0x10, 0x20, 0x30));
        assert!((a.unwrap() - 128.0 / 255.0).abs() < 1e-4);
        assert_eq!(parse_color("rgba(1, 2, 3, 0.5)").unwrap(), (Rgb::new(1, 2, 3), Some(0.5)));
        assert_eq!(parse_color("rgb(255,0,10)").unwrap(), (Rgb::new(255, 0, 10), None));
        for bad in ["#12", "red", "rgba(1,2)", "rgb(300,0,0)", "#gggggg"] {
            assert!(parse_color(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn rgba_alpha_feeds_paired_knob_and_warns_otherwise() {
        let p = parse("[ui]\nbar_top = \"#ffffff80\"\naccent = \"rgba(1,2,3,0.5)\"").unwrap();
        assert!((p.def.palette.style.bar_alpha - 128.0 / 255.0).abs() < 1e-3);
        assert_eq!(p.warnings.len(), 1);
        assert!(p.warnings[0].contains("line 3") && p.warnings[0].contains("ui.accent"), "{:?}", p.warnings);
    }

    #[test]
    fn validation_reports_line_and_key() {
        let err = parse("[meta]\nname = \"X\"\n[ui]\naccent = \"#zz0000\"\nbar_alpha = 2\nglossy = \"yes\"\n").unwrap_err();
        assert!(err.contains("line 4: ui.accent: invalid color"), "{err}");
        assert!(err.contains("line 5: ui.bar_alpha: 2.0 is out of range (0.0 to 1.0)"), "{err}");
        assert!(err.contains("line 6: ui.glossy: expected true or false"), "{err}");
        let err = parse("[meta]\nbase = \"Nope\"").unwrap_err();
        assert!(err.contains("line 2: meta.base: unknown theme \"Nope\""), "{err}");
        let err = parse("[ui\naccent = 1").unwrap_err();
        assert!(err.starts_with("line 1, column"), "{err}");
    }

    #[test]
    fn unknown_keys_warn_with_hint() {
        let p = parse("[ui]\nbackground = \"#000000\"\n[colors]\nx = 1\n").unwrap();
        assert_eq!(p.warnings.len(), 2, "{:?}", p.warnings);
        assert!(p.warnings[0].contains("line 2: unknown key ui.background ignored (did you mean [terminal] background?)"));
        assert!(p.warnings[1].contains("unknown section [colors]"));
    }

    #[test]
    fn terminal_aliases_and_auto() {
        let p = parse("[terminal]\nred = \"#ff0000\"\nbright_white = \"#fefefe\"\ncursor = \"auto\"\nselection_background = \"#333333\"").unwrap();
        assert_eq!(p.def.term.ansi[1], Some(Rgb::new(0xff, 0, 0)));
        assert_eq!(p.def.term.ansi[15], Some(Rgb::new(0xfe, 0xfe, 0xfe)));
        assert_eq!(p.def.term.cursor, None);
        assert_eq!(p.def.term.selection, Some(Rgb::new(0x33, 0x33, 0x33)));
    }

    #[test]
    fn builtins_round_trip_through_toml() {
        for id in StudioThemeId::ALL {
            let def = ThemeDef::builtin(id);
            let full = to_toml(&def, false);
            let back = parse_theme(&full, "x", &resolve_builtin).unwrap();
            assert!(back.warnings.is_empty(), "{id:?}: {:?}", back.warnings);
            assert_eq!(back.def.palette, def.palette, "{id:?} palette\n{full}");
            assert_eq!(back.def.term, def.term, "{id:?} terminal");
            assert_eq!(back.def.name, def.name);
            // The compact form is just the meta block.
            let compact = to_toml(&def, true);
            assert!(!compact.contains("[ui]"), "{id:?}\n{compact}");
            let back = parse_theme(&compact, "x", &resolve_builtin).unwrap().def;
            assert_eq!(back.palette, def.palette);
        }
    }

    #[test]
    fn edited_theme_round_trips_and_shares() {
        let mut def = ThemeDef::builtin(StudioThemeId::Aero);
        def.name = "Neon \"Night\"".into();
        def.author = "me".into();
        def.palette.accent = Rgb::new(1, 2, 3);
        def.palette.style.gloss_alpha = 0.33;
        def.term.ansi[9] = Some(Rgb::new(9, 9, 9));
        def.term.cursor = None;
        def.font_family = Some("Cascadia Code".into());
        def.font_size = Some(13.5);
        for compact in [false, true] {
            let back = parse_theme(&to_toml(&def, compact), "x", &resolve_builtin).unwrap().def;
            assert_eq!(back.palette, def.palette, "compact={compact}");
            assert_eq!(back.term, def.term, "compact={compact}");
            assert_eq!(
                (&back.name, &back.author, &back.version, &back.description, back.root),
                (&def.name, &def.author, &def.version, &def.description, def.root),
                "compact={compact}"
            );
            assert_eq!((&back.font_family, back.font_size), (&def.font_family, def.font_size), "compact={compact}");
        }
        let code = share_string(&def);
        assert!(code.starts_with(SHARE_PREFIX));
        let pasted = format!("try my theme: {code} :)");
        let toml = decode_share(&pasted).unwrap();
        let back = parse_theme(&toml, "x", &resolve_builtin).unwrap().def;
        assert_eq!(back.palette, def.palette);
        assert_eq!(back.term, def.term);
        assert_eq!(back.name, def.name);
        assert!(decode_share("jcode-theme:@@@").is_err());
    }

    #[test]
    fn base64_matches_reference_vectors() {
        for (plain, enc) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            assert_eq!(b64_encode(plain.as_bytes()), enc);
            assert_eq!(b64_decode(enc).unwrap(), plain.as_bytes());
        }
        assert_eq!(b64_decode("Zm9v\nYmFy").unwrap(), b"foobar");
    }

    #[test]
    fn collision_names_get_suffix() {
        let taken = ["Ocean", "Ocean (2)", "aero glass"];
        let t = |n: &str| taken.iter().any(|x| x.eq_ignore_ascii_case(n));
        assert_eq!(unique_name("Ocean", &t), "Ocean (3)");
        assert_eq!(unique_name("Ocean (2)", &t), "Ocean (3)");
        assert_eq!(unique_name("Aero Glass", &t), "Aero Glass (2)");
        assert_eq!(unique_name("Fresh", &t), "Fresh");
        assert_eq!(slug("Neon / Night!!"), "neon-night");
        assert_eq!(slug("***"), "theme");
    }

    #[test]
    fn scan_resolves_user_bases_and_reports_errors() {
        let dir = tempfile::tempdir().unwrap();
        let w = |name: &str, body: &str| fs::write(dir.path().join(name), body).unwrap();
        w("parent.jcode-theme.toml", "[meta]\nname = \"Parent\"\nbase = \"Warm Ember\"\n[ui]\naccent = \"#010203\"");
        w("child.jcode-theme.toml", "[meta]\nname = \"Child\"\nbase = \"Parent\"\n[ui]\ndanger = \"#040506\"");
        w("broken.jcode-theme.toml", "[ui]\naccent = 5");
        w("dup.jcode-theme.toml", "[meta]\nname = \"aero glass\"");
        let entries = scan_dir_at(dir.path(), &[]);
        let get = |n: &str| entries.iter().find(|e| e.name == n).unwrap_or_else(|| panic!("{n}: {entries:#?}"));
        let child = get("Child");
        assert_eq!(child.def.palette.accent, Rgb::new(1, 2, 3));
        assert_eq!(child.def.palette.danger, Rgb::new(4, 5, 6));
        assert_eq!(child.def.root, StudioThemeId::WarmEmber);
        assert!(get("broken").error.as_deref().unwrap().contains("line 2: ui.accent"));
        assert!(!get("aero glass (2)").warnings.is_empty());
        // Unchanged files keep their revision across scans.
        let again = scan_dir_at(dir.path(), &entries);
        let child2 = again.iter().find(|e| e.name == "Child").unwrap();
        assert!(Arc::ptr_eq(&child.def, &child2.def));
    }

    #[test]
    fn hsv_round_trips_and_nudges() {
        for c in [Rgb::new(0xa8, 0x55, 0xf7), Rgb::new(0, 0, 0), Rgb::new(0xff, 0xff, 0xff), Rgb::new(0x12, 0x80, 0x33)] {
            let (h, s, v) = to_hsv(c);
            assert_eq!(from_hsv(h, s, v), c);
            assert_eq!(nudge_lightness(c, 0.0), from_hsl(to_hsl(c).0, to_hsl(c).1, to_hsl(c).2));
        }
        let c = Rgb::new(0x40, 0x40, 0x40);
        assert!(luminance(nudge_lightness(c, 0.1)) > luminance(c));
        assert!(luminance(nudge_lightness(c, -0.1)) < luminance(c));
        assert_ne!(nudge_lightness(c, 0.001), c);
    }

    #[test]
    fn custom_terminal_colors_apply_and_reset() {
        let mut cfg = UiConfig::default();
        let stock = cfg.colors.clone();
        let mut def = ThemeDef::builtin(StudioThemeId::T3Code);
        def.term.ansi[13] = Some(Rgb::new(1, 1, 1));
        def.term.search_match = Some(Rgb::new(2, 2, 2));
        def.term.foreground = Some(Rgb::new(3, 3, 3));
        apply_terminal(&def.palette, &def.term, &mut cfg);
        assert_eq!(cfg.colors.bright.magenta, Rgb::new(1, 1, 1));
        assert_eq!(cfg.colors.search.matches.background, CellRgb::Rgb(Rgb::new(2, 2, 2)));
        assert_eq!(cfg.colors.primary.foreground, Rgb::new(3, 3, 3));
        let plain = ThemeDef::builtin(StudioThemeId::T3Code);
        apply_terminal(&plain.palette, &plain.term, &mut cfg);
        assert_eq!(cfg.colors.bright, stock.bright);
        assert_eq!(cfg.colors.search, stock.search);
        assert_eq!(cfg.colors.primary.foreground, plain.palette.text_primary);
    }

    #[test]
    fn studio_toml_stays_compatible_with_custom_themes() {
        // Older studio.toml without theme_name still loads a built-in.
        let old = "theme = \"Aero\"\nfont_size_px = 14.0\n";
        let p: StudioProfile = toml::from_str(old).unwrap();
        assert_eq!((p.theme, p.theme_name.as_deref()), (StudioThemeId::Aero, None));
        assert!(p.custom_def().is_none());
        assert_eq!(p.theme_label(), StudioThemeId::Aero.name());
        // A built-in profile writes no theme_name key (older builds ignore nothing new).
        assert!(!toml::to_string_pretty(&p).unwrap().contains("theme_name"));

        // A custom theme keeps its built-in root in `theme`, so older builds fall back to it.
        let mut def = ThemeDef::builtin(StudioThemeId::WarmEmber);
        def.name = "Neon".into();
        def.palette.accent = Rgb::new(9, 8, 7);
        let mut p = StudioProfile::default();
        p.set_custom_theme(Arc::new(def.clone()));
        let raw = toml::to_string_pretty(&p).unwrap();
        assert!(raw.contains("theme_name = \"Neon\""), "{raw}");
        let back: StudioProfile = toml::from_str(&raw).unwrap();
        assert_eq!(back.theme, StudioThemeId::WarmEmber);
        assert_eq!(back.theme_name.as_deref(), Some("Neon"));
        // Unresolved (theme file missing): label still shows the name, palette is the root.
        assert!(back.custom_def().is_none());
        assert_eq!(back.theme_label(), "Neon");
        assert_eq!(back.base_palette(), StudioThemeId::WarmEmber.palette());
        // Resolved: the custom palette applies.
        assert_eq!(p.base_palette().accent, Rgb::new(9, 8, 7));

        // Profile equality follows the theme revision (broadcast loop guard).
        let mut q = p.clone();
        assert!(q == p);
        let mut edited = def.clone();
        edited.bump();
        q.set_custom_theme(Arc::new(edited));
        assert!(q != p, "a new revision must look like a change");
        q.set_builtin_theme(StudioThemeId::WarmEmber);
        assert!(q.theme_name.is_none() && q.custom_def().is_none());
    }
}
