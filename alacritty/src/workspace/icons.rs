//! Central chrome icon table: every named icon has an Emoji, a Symbol and a Plain variant.
//!
//! Rendering notes (Windows, crossfont DirectWrite): glyphs missing from the primary font go
//! through the system fallback (Segoe UI Symbol / Segoe UI Emoji) and are rasterized as alpha
//! masks, so emoji draw as crisp monochrome silhouettes tinted with the text color. Emoji
//! variants only use Emoji_Presentation code points (no U+FE0F): the renderer gives every char
//! `max(width, 1)` cells, so a variation selector would leak an extra blank cell. Symbol
//! variants are all 1 cell, emoji variants 2 cells (chevrons stay 1 cell in every mode), which
//! keeps layouts stable when switching modes. Widths are measured with `unicode-width`,
//! exactly like `Renderer::draw_string`.

use std::cell::Cell;

use serde::{Deserialize, Serialize};
use unicode_width::UnicodeWidthChar;

/// Icon presentation picked in Settings ("Icons: Emoji / Symbols / Off").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum IconStyle {
    Emoji,
    #[default]
    Symbols,
    Off,
}

impl IconStyle {
    pub const ALL: [Self; 3] = [Self::Emoji, Self::Symbols, Self::Off];

    pub fn next(self) -> Self {
        match self {
            Self::Emoji => Self::Symbols,
            Self::Symbols => Self::Off,
            Self::Off => Self::Emoji,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Emoji => "Emoji",
            Self::Symbols => "Symbols",
            Self::Off => "Off",
        }
    }
}

/// Named chrome icons. Some (Stop, Queue, Send, Tokens, Skills, Plugins, Shortcuts) are for
/// the pane action and view lanes and may be unused in a given build.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    NewThread,
    Project,
    Thread,
    Recent,
    Views,
    Sessions,
    Tasks,
    Images,
    Settings,
    Diagnostics,
    Model,
    Effort,
    Split,
    Pane,
    Close,
    Popout,
    CollapseSidebar,
    ExpandSidebar,
    Folded,
    Unfolded,
    GitBranch,
    Save,
    Theme,
    Search,
    Stop,
    Queue,
    Send,
    Tokens,
    Skills,
    Plugins,
    Shortcuts,
    Warning,
    Success,
    Running,
}

/// `(emoji, symbol, plain)` per icon.
type Variants = (&'static str, &'static str, &'static str);

impl Icon {
    #[allow(dead_code)]
    pub const ALL: [Icon; 34] = [
        Self::NewThread,
        Self::Project,
        Self::Thread,
        Self::Recent,
        Self::Views,
        Self::Sessions,
        Self::Tasks,
        Self::Images,
        Self::Settings,
        Self::Diagnostics,
        Self::Model,
        Self::Effort,
        Self::Split,
        Self::Pane,
        Self::Close,
        Self::Popout,
        Self::CollapseSidebar,
        Self::ExpandSidebar,
        Self::Folded,
        Self::Unfolded,
        Self::GitBranch,
        Self::Save,
        Self::Theme,
        Self::Search,
        Self::Stop,
        Self::Queue,
        Self::Send,
        Self::Tokens,
        Self::Skills,
        Self::Plugins,
        Self::Shortcuts,
        Self::Warning,
        Self::Success,
        Self::Running,
    ];

    /// Icons drawn as thin chrome arrows in every mode (same 1-cell glyph for Emoji).
    #[allow(dead_code)]
    pub fn is_chevron(self) -> bool {
        matches!(self, Self::CollapseSidebar | Self::ExpandSidebar | Self::Folded | Self::Unfolded)
    }

    fn variants(self) -> Variants {
        match self {
            Self::NewThread => ("\u{2795}", "+", "+"),
            Self::Project => ("\u{1f4c1}", "\u{2302}", "P"),
            Self::Thread => ("\u{1f9f5}", "\u{25c7}", "T"),
            Self::Recent => ("\u{1f558}", "\u{25f7}", "R"),
            Self::Views => ("\u{1f4d1}", "\u{25a6}", "V"),
            Self::Sessions => ("\u{1f4ac}", "\u{25a4}", "S"),
            Self::Tasks => ("\u{1f4cb}", "\u{2263}", "T"),
            Self::Images => ("\u{1f4f7}", "\u{25a3}", "I"),
            Self::Settings => ("\u{1f527}", "\u{26ed}", "S"),
            Self::Diagnostics => ("\u{1f4a1}", "\u{25c9}", "D"),
            Self::Model => ("\u{1f9e0}", "\u{25c6}", ""),
            Self::Effort => ("\u{26a1}", "\u{21af}", ""),
            Self::Split => ("\u{1fa9f}", "\u{25eb}", "|"),
            Self::Pane => ("\u{1f532}", "\u{229e}", ""),
            Self::Close => ("\u{274c}", "\u{2715}", "\u{00d7}"),
            Self::Popout => ("\u{1f4e4}", "\u{21d7}", "\u{2191}"),
            Self::CollapseSidebar => ("\u{00ab}", "\u{00ab}", "\u{00ab}"),
            Self::ExpandSidebar => ("\u{00bb}", "\u{00bb}", "\u{00bb}"),
            Self::Folded => ("\u{25b8}", "\u{25b8}", "\u{25b8}"),
            Self::Unfolded => ("\u{25be}", "\u{25be}", "\u{25be}"),
            Self::GitBranch => ("\u{1f33f}", "\u{2442}", "\u{2387}"),
            Self::Save => ("\u{1f4be}", "\u{2913}", ""),
            Self::Theme => ("\u{1f3a8}", "\u{25d0}", ""),
            Self::Search => ("\u{1f50d}", "\u{2315}", "/"),
            Self::Stop => ("\u{1f6d1}", "\u{25a0}", "Stop"),
            Self::Queue => ("\u{1f4e5}", "\u{22ef}", "Queue"),
            Self::Send => ("\u{1f680}", "\u{25b7}", ">"),
            Self::Tokens => ("\u{1f4ca}", "\u{25c8}", ""),
            Self::Skills => ("\u{2728}", "\u{2605}", ""),
            Self::Plugins => ("\u{1f9e9}", "\u{29c9}", ""),
            Self::Shortcuts => ("\u{1f511}", "\u{2318}", ""),
            Self::Warning => ("\u{2757}", "\u{25b3}", "!"),
            Self::Success => ("\u{2705}", "\u{2713}", ""),
            Self::Running => ("\u{23f3}", "\u{25cf}", "*"),
        }
    }

    /// Glyph for `style`; `Off` gives the plain text fallback (may be empty).
    pub fn get(self, style: IconStyle) -> &'static str {
        let (emoji, symbol, plain) = self.variants();
        match style {
            IconStyle::Emoji => emoji,
            IconStyle::Symbols => symbol,
            IconStyle::Off => plain,
        }
    }

    /// Glyph for standalone buttons/rail cells in the current style (never empty).
    pub fn glyph(self) -> &'static str {
        let s = self.get(style());
        if s.is_empty() { self.get(IconStyle::Symbols) } else { s }
    }

    /// Decorative icon placed before a label: empty when icons are `Off`.
    pub fn prefix(self) -> &'static str {
        prefix_for(self, style())
    }

    /// Always 1-cell glyph for tight controls (close buttons, chevrons): the Symbol variant,
    /// or the plain fallback when icons are `Off`.
    pub fn compact(self) -> &'static str {
        let plain = self.get(IconStyle::Off);
        if style() == IconStyle::Off && cells(plain) == 1 { plain } else { self.get(IconStyle::Symbols) }
    }
}

/// Decorative prefix for `style` (empty when `Off`).
pub fn prefix_for(icon: Icon, style: IconStyle) -> &'static str {
    if style == IconStyle::Off { "" } else { icon.get(style) }
}

/// Dropdown pill arrow (1 cell): small triangles, or `v`/`^` when icons are `Off`.
pub fn dropdown_arrow(open: bool) -> &'static str {
    match (style(), open) {
        (IconStyle::Off, true) => "^",
        (IconStyle::Off, false) => "v",
        (_, true) => "\u{25b4}",
        (_, false) => "\u{25be}",
    }
}

/// Icon for an info view kind (tab chips, pane headers).
pub fn info_icon(kind: crate::workspace::info_pane::InfoKind) -> Icon {
    use crate::workspace::info_pane::InfoKind;
    match kind {
        InfoKind::Sessions => Icon::Sessions,
        InfoKind::Tasks => Icon::Tasks,
        InfoKind::Graphics => Icon::Images,
        InfoKind::Customize => Icon::Settings,
        InfoKind::Diagnostics => Icon::Diagnostics,
        InfoKind::Shortcuts => Icon::Shortcuts,
        InfoKind::Tokens => Icon::Tokens,
        InfoKind::Skills => Icon::Skills,
        InfoKind::Plugins => Icon::Plugins,
        InfoKind::Themes => Icon::Theme,
    }
}

thread_local! {
    static STYLE: Cell<IconStyle> = const { Cell::new(IconStyle::Symbols) };
}

/// jcode's own glyph switch: `[display] emoji` in `~/.jcode/config.toml` (default true).
/// jcode reads it at startup (`output_style::set_emoji_enabled`), so new threads pick it up.
/// Cached after the first read so the Settings view never does file IO per frame.
static JCODE_EMOJI: std::sync::Mutex<Option<bool>> = std::sync::Mutex::new(None);

fn jcode_config_path() -> Option<std::path::PathBuf> {
    if let Some(home) = std::env::var_os("JCODE_HOME").filter(|v| !v.is_empty()) {
        return Some(std::path::PathBuf::from(home).join("config.toml"));
    }
    home::home_dir().map(|h| h.join(".jcode").join("config.toml"))
}

fn parse_jcode_emoji(raw: &str) -> bool {
    raw.parse::<toml_edit::DocumentMut>()
        .ok()
        .and_then(|doc| doc.get("display")?.get("emoji")?.as_bool())
        .unwrap_or(true)
}

/// Whether jcode prints emoji in its TUI.
pub fn jcode_emoji() -> bool {
    let mut cached = JCODE_EMOJI.lock().unwrap_or_else(|e| e.into_inner());
    *cached.get_or_insert_with(|| {
        jcode_config_path().and_then(|p| std::fs::read_to_string(p).ok()).is_none_or(|raw| parse_jcode_emoji(&raw))
    })
}

/// Set `[display] emoji` in `raw`, keeping all other formatting.
fn set_jcode_emoji_in(raw: &str, on: bool) -> Result<String, String> {
    let mut doc = raw.parse::<toml_edit::DocumentMut>().map_err(|e| e.to_string())?;
    if !doc.contains_table("display") {
        doc["display"] = toml_edit::table();
    }
    doc["display"]["emoji"] = toml_edit::value(on);
    Ok(doc.to_string())
}

/// Flip jcode's `display.emoji`, backing up `config.toml` to `config.toml.jcode-plus.bak`
/// first (once). Returns the new value.
pub fn toggle_jcode_emoji() -> Result<bool, String> {
    let path = jcode_config_path().ok_or("no home directory")?;
    let raw = std::fs::read_to_string(&path).unwrap_or_default();
    let on = !parse_jcode_emoji(&raw);
    let next = set_jcode_emoji_in(&raw, on)?;
    if !raw.is_empty() {
        let backup = path.with_extension("toml.jcode-plus.bak");
        if !backup.exists() {
            std::fs::write(&backup, &raw).map_err(|e| e.to_string())?;
        }
    } else if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, next).map_err(|e| e.to_string())?;
    *JCODE_EMOJI.lock().unwrap_or_else(|e| e.into_inner()) = Some(on);
    Ok(on)
}

/// Set the icon style used by chrome builders on this (render) thread.
pub fn set_style(style: IconStyle) {
    STYLE.with(|s| s.set(style));
}

/// Icon style for the current frame.
pub fn style() -> IconStyle {
    STYLE.with(Cell::get)
}

/// Terminal cells taken by `s`, measured like `Renderer::draw_string` (`max(width, 1)`).
pub fn cells(s: &str) -> usize {
    s.chars().map(|c| c.width().unwrap_or(1).max(1)).sum()
}

/// Narrow (1-cell) symbols whose fallback glyph is drawn wider than a Consolas cell and
/// bleeds into the next one (measured in jcode+ screenshots). Symbols mode avoids code points
/// with the Unicode Emoji property (DirectWrite maps those to Segoe UI Emoji, which draws
/// them double width), so this list stays short.
const OVERHANG: [char; 4] = ['\u{26ed}', '\u{2605}', '\u{2318}', '\u{29c9}'];

/// Cells an icon visually occupies: [`cells`] plus one for overhanging fallback glyphs.
pub fn span(s: &str) -> usize {
    cells(s) + s.chars().filter(|c| OVERHANG.contains(c)).count()
}

/// `icon label` as one string (single allocation), `label` ellipsized so the whole string
/// fits in `max_cells`. Without an icon (`Off`) this is just the ellipsized label.
pub fn labeled(icon: &str, label: &str, max_cells: usize) -> String {
    let pad = if icon.is_empty() { 0 } else { span(icon) - cells(icon) + 1 };
    let slot = if icon.is_empty() { 0 } else { cells(icon) + pad };
    if slot > max_cells {
        return clip_cells(label, max_cells);
    }
    let body = clip_cells(label, max_cells - slot);
    let mut out = String::with_capacity(icon.len() + pad + body.len());
    if !icon.is_empty() {
        out.push_str(icon);
        out.extend(std::iter::repeat_n(' ', pad));
    }
    out.push_str(&body);
    out
}

/// Clip `s` to `max` cells, appending `..` when cut.
pub fn clip_cells(s: &str, max: usize) -> String {
    if cells(s) <= max {
        return s.to_string();
    }
    let room = max.saturating_sub(2);
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(1).max(1);
        if used + w > room {
            break;
        }
        used += w;
        out.push(c);
    }
    if max >= 2 {
        out.push_str("..");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_complete_and_unique() {
        for (i, a) in Icon::ALL.iter().enumerate() {
            assert!(!Icon::ALL[i + 1..].contains(a), "{a:?} listed twice");
            for style in [IconStyle::Emoji, IconStyle::Symbols] {
                assert!(!a.get(style).is_empty(), "{a:?} {style:?}");
                assert!(!a.glyph().is_empty());
            }
        }
        // Distinct symbols and emoji (chevrons aside) so icons stay recognizable.
        for style in [IconStyle::Emoji, IconStyle::Symbols] {
            let mut seen: Vec<&str> = Vec::new();
            for icon in Icon::ALL {
                let g = icon.get(style);
                if icon != Icon::NewThread || style != IconStyle::Symbols {
                    assert!(!seen.contains(&g), "{icon:?} {style:?} duplicates {g}");
                }
                seen.push(g);
            }
        }
    }

    #[test]
    fn widths_per_variant_are_stable() {
        for icon in Icon::ALL {
            let (emoji, symbol, plain) = icon.variants();
            for s in [emoji, symbol, plain] {
                assert!(!s.contains('\u{fe0f}') && !s.contains('\u{fe0e}'), "{icon:?}: selector");
                assert!(s.chars().all(|c| c.width().is_some_and(|w| w > 0)), "{icon:?}: zero width");
            }
            assert_eq!(cells(symbol), 1, "{icon:?} symbol {symbol}");
            assert_eq!(symbol.chars().count(), 1, "{icon:?}");
            // Emoji-property code points get mapped to Segoe UI Emoji and drawn double width
            // (seen in jcode+ screenshots), so Symbols mode must never use them.
            const EMOJI_PROPERTY: [char; 12] = [
                '\u{2699}', '\u{26a0}', '\u{2611}', '\u{25b6}', '\u{2197}', '\u{2714}', '\u{2716}',
                '\u{25fc}', '\u{2b50}', '\u{23f9}', '\u{2328}', '\u{2702}',
            ];
            assert!(!symbol.chars().any(|c| EMOJI_PROPERTY.contains(&c)), "{icon:?} {symbol}");
            let want = if icon.is_chevron() { 1 } else { 2 };
            assert_eq!(cells(emoji), want, "{icon:?} emoji {emoji}");
            assert_eq!(emoji.chars().count(), 1, "{icon:?}");
        }
    }

    #[test]
    fn style_cycle_and_prefix() {
        let mut s = IconStyle::default();
        assert_eq!(s, IconStyle::Symbols);
        for _ in 0..3 {
            s = s.next();
        }
        assert_eq!(s, IconStyle::Symbols);
        assert_eq!(IconStyle::Symbols.next(), IconStyle::Off);
        assert_eq!(prefix_for(Icon::Project, IconStyle::Off), "");
        assert_eq!(Icon::Project.get(IconStyle::Off), "P");
        set_style(IconStyle::Off);
        assert_eq!(Icon::Model.glyph(), "\u{25c6}", "standalone never empty");
        set_style(IconStyle::Symbols);
    }

    #[test]
    fn labeled_fits_cells() {
        let s = labeled("\u{1f4c1}", "a very long project name", 12);
        assert_eq!(cells(&s), 12, "{s}");
        assert!(s.ends_with(".."));
        assert_eq!(labeled("", "abc", 10), "abc");
        assert_eq!(labeled("\u{2302}", "abc", 10), "\u{2302} abc");
        assert_eq!(cells(&labeled("\u{1f9e0}", "x", 1)), 1);
    }

    #[test]
    fn profile_icons_default_and_roundtrip() {
        use crate::workspace::theme::StudioProfile;
        // Older studio.toml without `icons` loads as Symbols.
        let old: StudioProfile = toml::from_str("theme = \"T3Code\"\nopacity = 1.0\n").unwrap();
        assert_eq!(old.icons, IconStyle::Symbols);
        for style in IconStyle::ALL {
            let p = StudioProfile { icons: style, ..Default::default() };
            let back: StudioProfile = toml::from_str(&toml::to_string_pretty(&p).unwrap()).unwrap();
            assert_eq!(back.icons, style);
        }
    }

    #[test]
    fn compact_and_arrows_stay_one_cell() {
        for style in IconStyle::ALL {
            set_style(style);
            for icon in Icon::ALL {
                assert_eq!(cells(icon.compact()), 1, "{icon:?} {style:?}");
            }
            assert_eq!(cells(dropdown_arrow(true)), 1);
            assert_eq!(cells(dropdown_arrow(false)), 1);
        }
        set_style(IconStyle::Symbols);
    }

    #[test]
    fn jcode_emoji_key_edit_preserves_config() {
        let raw = "# keep\n[display]\ndiff_mode = \"inline\"\nemoji = true\n\n[features]\nx = 1\n";
        assert!(parse_jcode_emoji(raw));
        let off = set_jcode_emoji_in(raw, false).unwrap();
        assert!(!parse_jcode_emoji(&off));
        assert!(off.contains("# keep") && off.contains("diff_mode = \"inline\"") && off.contains("[features]"));
        assert!(parse_jcode_emoji(""), "jcode default is on");
        let fresh = set_jcode_emoji_in("", false).unwrap();
        assert!(!parse_jcode_emoji(&fresh));
    }

    #[test]
    fn labeled_fits_cells_all_icons() {
        for style in IconStyle::ALL {
            for icon in Icon::ALL {
                let s = labeled(prefix_for(icon, style), "Label text here", 10);
                assert!(cells(&s) <= 10, "{icon:?} {style:?} {s}");
            }
        }
    }
}
