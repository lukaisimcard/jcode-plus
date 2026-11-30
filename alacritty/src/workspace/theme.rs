//! T3-inspired studio theme presets and persistent workspace customization profile.

use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::UiConfig;
use crate::config::jcode::studio_config_dir;
use crate::config::ui_config::Percentage;
use crate::display::color::Rgb;
use crate::workspace::chrome::mix;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum StudioThemeId {
    /// t3code-style zinc dark with violet/pink accents (default).
    #[default]
    T3Code,
    OnyxBlack,
    T3Obsidian,
    MidnightSlate,
    EmeraldStudio,
    WarmEmber,
    DaylightStudio,
}

impl StudioThemeId {
    pub const ALL: [Self; 7] = [
        Self::T3Code,
        Self::OnyxBlack,
        Self::T3Obsidian,
        Self::MidnightSlate,
        Self::EmeraldStudio,
        Self::WarmEmber,
        Self::DaylightStudio,
    ];

    pub fn next(self) -> Self {
        match self {
            Self::T3Code => Self::OnyxBlack,
            Self::OnyxBlack => Self::T3Obsidian,
            Self::T3Obsidian => Self::MidnightSlate,
            Self::MidnightSlate => Self::EmeraldStudio,
            Self::EmeraldStudio => Self::WarmEmber,
            Self::WarmEmber => Self::DaylightStudio,
            Self::DaylightStudio => Self::T3Code,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::T3Code => "T3 Code",
            Self::OnyxBlack => "Onyx Black",
            Self::T3Obsidian => "T3 Obsidian",
            Self::MidnightSlate => "Midnight Slate",
            Self::EmeraldStudio => "Emerald Studio",
            Self::WarmEmber => "Warm Ember",
            Self::DaylightStudio => "Daylight Studio",
        }
    }

    pub fn palette(self) -> StudioPalette {
        match self {
            Self::T3Code => StudioPalette {
                window_bg: Rgb::new(0x0f, 0x0f, 0x10),
                sidebar_bg: Rgb::new(0x0c, 0x0c, 0x0d),
                topbar_bg: Rgb::new(0x0f, 0x0f, 0x10),
                statusbar_bg: Rgb::new(0x0f, 0x0f, 0x10),
                pane_bg: Rgb::new(0x0f, 0x0f, 0x10),
                pane_header_bg: Rgb::new(0x18, 0x18, 0x1b),
                pill_bg: Rgb::new(0x18, 0x18, 0x1b),
                pill_active_bg: Rgb::new(0x27, 0x27, 0x2a),
                border: Rgb::new(0x27, 0x27, 0x2a),
                border_focus: Rgb::new(0x6d, 0x3a, 0x9c),
                text_primary: Rgb::new(0xf4, 0xf4, 0xf5),
                text_muted: Rgb::new(0xa1, 0xa1, 0xaa),
                accent: Rgb::new(0xa8, 0x55, 0xf7),
                accent_alt: Rgb::new(0xec, 0x48, 0x99),
                success: Rgb::new(0x4a, 0xde, 0x80),
                warning: Rgb::new(0xfa, 0xcc, 0x15),
                danger: Rgb::new(0xf8, 0x71, 0x71),
                is_light: false,
            },
            Self::OnyxBlack => StudioPalette {
                window_bg: Rgb::new(0x00, 0x00, 0x00),
                sidebar_bg: Rgb::new(0x05, 0x05, 0x06),
                topbar_bg: Rgb::new(0x05, 0x05, 0x06),
                statusbar_bg: Rgb::new(0x05, 0x05, 0x06),
                pane_bg: Rgb::new(0x00, 0x00, 0x00),
                pane_header_bg: Rgb::new(0x08, 0x08, 0x0a),
                pill_bg: Rgb::new(0x0d, 0x0d, 0x10),
                pill_active_bg: Rgb::new(0x15, 0x15, 0x1a),
                border: Rgb::new(0x18, 0x18, 0x1e),
                border_focus: Rgb::new(0x2d, 0x2d, 0x36),
                text_primary: Rgb::new(0xec, 0xec, 0xef),
                text_muted: Rgb::new(0x6e, 0x6e, 0x78),
                accent: Rgb::new(0x8b, 0x9c, 0xff),
                accent_alt: Rgb::new(0x38, 0xbd, 0xf8),
                success: Rgb::new(0x34, 0xd3, 0x99),
                warning: Rgb::new(0xfb, 0xbf, 0x24),
                danger: Rgb::new(0xf8, 0x71, 0x71),
                is_light: false,
            },
            Self::T3Obsidian => StudioPalette {
                window_bg: Rgb::new(0x09, 0x0b, 0x10),
                sidebar_bg: Rgb::new(0x0e, 0x11, 0x18),
                topbar_bg: Rgb::new(0x0d, 0x10, 0x17),
                statusbar_bg: Rgb::new(0x0d, 0x10, 0x17),
                pane_bg: Rgb::new(0x0b, 0x0d, 0x14),
                pane_header_bg: Rgb::new(0x13, 0x17, 0x22),
                pill_bg: Rgb::new(0x17, 0x1c, 0x28),
                pill_active_bg: Rgb::new(0x21, 0x28, 0x3b),
                border: Rgb::new(0x22, 0x29, 0x3a),
                border_focus: Rgb::new(0x7c, 0x8c, 0xff),
                text_primary: Rgb::new(0xe6, 0xea, 0xf4),
                text_muted: Rgb::new(0x7d, 0x87, 0xa2),
                accent: Rgb::new(0x7c, 0x8c, 0xff),
                accent_alt: Rgb::new(0x38, 0xbd, 0xf8),
                success: Rgb::new(0x34, 0xd3, 0x99),
                warning: Rgb::new(0xfb, 0xbf, 0x24),
                danger: Rgb::new(0xf8, 0x71, 0x71),
                is_light: false,
            },
            Self::MidnightSlate => StudioPalette {
                window_bg: Rgb::new(0x08, 0x0b, 0x10),
                sidebar_bg: Rgb::new(0x0d, 0x11, 0x17),
                topbar_bg: Rgb::new(0x0c, 0x10, 0x16),
                statusbar_bg: Rgb::new(0x0c, 0x10, 0x16),
                pane_bg: Rgb::new(0x0a, 0x0e, 0x14),
                pane_header_bg: Rgb::new(0x14, 0x1a, 0x22),
                pill_bg: Rgb::new(0x1a, 0x20, 0x29),
                pill_active_bg: Rgb::new(0x24, 0x2c, 0x38),
                border: Rgb::new(0x2a, 0x32, 0x3d),
                border_focus: Rgb::new(0x58, 0xa6, 0xff),
                text_primary: Rgb::new(0xe6, 0xed, 0xf3),
                text_muted: Rgb::new(0x7d, 0x85, 0x90),
                accent: Rgb::new(0x58, 0xa6, 0xff),
                accent_alt: Rgb::new(0x39, 0xd3, 0x53),
                success: Rgb::new(0x3f, 0xb9, 0x50),
                warning: Rgb::new(0xd2, 0x99, 0x22),
                danger: Rgb::new(0xf8, 0x51, 0x49),
                is_light: false,
            },
            Self::EmeraldStudio => StudioPalette {
                window_bg: Rgb::new(0x07, 0x0f, 0x0e),
                sidebar_bg: Rgb::new(0x0c, 0x15, 0x14),
                topbar_bg: Rgb::new(0x0b, 0x14, 0x13),
                statusbar_bg: Rgb::new(0x0b, 0x14, 0x13),
                pane_bg: Rgb::new(0x09, 0x11, 0x10),
                pane_header_bg: Rgb::new(0x11, 0x1e, 0x1c),
                pill_bg: Rgb::new(0x16, 0x26, 0x24),
                pill_active_bg: Rgb::new(0x1e, 0x33, 0x2f),
                border: Rgb::new(0x23, 0x39, 0x35),
                border_focus: Rgb::new(0x34, 0xd3, 0x99),
                text_primary: Rgb::new(0xe2, 0xf2, 0xee),
                text_muted: Rgb::new(0x76, 0x94, 0x8e),
                accent: Rgb::new(0x34, 0xd3, 0x99),
                accent_alt: Rgb::new(0x2d, 0xd4, 0xbf),
                success: Rgb::new(0x34, 0xd3, 0x99),
                warning: Rgb::new(0xfb, 0xbf, 0x24),
                danger: Rgb::new(0xf8, 0x71, 0x71),
                is_light: false,
            },
            Self::WarmEmber => StudioPalette {
                window_bg: Rgb::new(0x10, 0x0d, 0x0c),
                sidebar_bg: Rgb::new(0x16, 0x12, 0x10),
                topbar_bg: Rgb::new(0x15, 0x11, 0x0f),
                statusbar_bg: Rgb::new(0x15, 0x11, 0x0f),
                pane_bg: Rgb::new(0x12, 0x0f, 0x0e),
                pane_header_bg: Rgb::new(0x1e, 0x18, 0x15),
                pill_bg: Rgb::new(0x27, 0x20, 0x1c),
                pill_active_bg: Rgb::new(0x36, 0x2b, 0x25),
                border: Rgb::new(0x38, 0x2d, 0x27),
                border_focus: Rgb::new(0xf5, 0x9e, 0x0b),
                text_primary: Rgb::new(0xf3, 0xea, 0xe4),
                text_muted: Rgb::new(0xa0, 0x8d, 0x83),
                accent: Rgb::new(0xf5, 0x9e, 0x0b),
                accent_alt: Rgb::new(0xfb, 0x71, 0x85),
                success: Rgb::new(0x4a, 0xde, 0x80),
                warning: Rgb::new(0xfb, 0xbf, 0x24),
                danger: Rgb::new(0xfb, 0x71, 0x85),
                is_light: false,
            },
            Self::DaylightStudio => StudioPalette {
                window_bg: Rgb::new(0xec, 0xf0, 0xf6),
                sidebar_bg: Rgb::new(0xe4, 0xe9, 0xf2),
                topbar_bg: Rgb::new(0xe8, 0xed, 0xf5),
                statusbar_bg: Rgb::new(0xe8, 0xed, 0xf5),
                pane_bg: Rgb::new(0xf9, 0xfa, 0xfc),
                pane_header_bg: Rgb::new(0xf0, 0xf3, 0xf9),
                pill_bg: Rgb::new(0xdc, 0xe3, 0xee),
                pill_active_bg: Rgb::new(0xcf, 0xd8, 0xe8),
                border: Rgb::new(0xc7, 0xd0, 0xdf),
                border_focus: Rgb::new(0x4f, 0x46, 0xe5),
                text_primary: Rgb::new(0x11, 0x18, 0x27),
                text_muted: Rgb::new(0x64, 0x74, 0x8b),
                accent: Rgb::new(0x4f, 0x46, 0xe5),
                accent_alt: Rgb::new(0x02, 0x84, 0xc7),
                success: Rgb::new(0x05, 0x96, 0x69),
                warning: Rgb::new(0xd9, 0x77, 0x06),
                danger: Rgb::new(0xdc, 0x26, 0x26),
                is_light: true,
            },
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct StudioPalette {
    pub window_bg: Rgb,
    pub sidebar_bg: Rgb,
    pub topbar_bg: Rgb,
    pub statusbar_bg: Rgb,
    pub pane_bg: Rgb,
    pub pane_header_bg: Rgb,
    pub pill_bg: Rgb,
    pub pill_active_bg: Rgb,
    pub border: Rgb,
    pub border_focus: Rgb,
    pub text_primary: Rgb,
    pub text_muted: Rgb,
    pub accent: Rgb,
    pub accent_alt: Rgb,
    pub success: Rgb,
    pub warning: Rgb,
    pub danger: Rgb,
    pub is_light: bool,
}

impl StudioPalette {
    /// Subtle hover background for chrome controls drawn over `base`.
    pub fn hover_on(&self, base: Rgb) -> Rgb {
        let target = if self.is_light { Rgb::new(0, 0, 0) } else { Rgb::new(0xff, 0xff, 0xff) };
        mix(base, target, 0.07)
    }

    /// Dimmer secondary text (between muted text and background).
    pub fn text_faint(&self) -> Rgb {
        mix(self.text_muted, self.window_bg, 0.35)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum AccentOverride {
    #[default]
    ThemeDefault,
    Indigo,
    SkyCyan,
    Mint,
    Amber,
    Rose,
    Violet,
    Pink,
}

impl AccentOverride {
    pub fn next(self) -> Self {
        match self {
            Self::ThemeDefault => Self::Indigo,
            Self::Indigo => Self::SkyCyan,
            Self::SkyCyan => Self::Mint,
            Self::Mint => Self::Amber,
            Self::Amber => Self::Rose,
            Self::Rose => Self::Violet,
            Self::Violet => Self::Pink,
            Self::Pink => Self::ThemeDefault,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ThemeDefault => "Theme",
            Self::Indigo => "Indigo",
            Self::SkyCyan => "Cyan",
            Self::Mint => "Mint",
            Self::Amber => "Amber",
            Self::Rose => "Rose",
            Self::Violet => "Violet",
            Self::Pink => "Pink",
        }
    }

    pub fn rgb(self) -> Option<Rgb> {
        match self {
            Self::ThemeDefault => None,
            Self::Indigo => Some(Rgb::new(0x7c, 0x8c, 0xff)),
            Self::SkyCyan => Some(Rgb::new(0x38, 0xbd, 0xf8)),
            Self::Mint => Some(Rgb::new(0x34, 0xd3, 0x99)),
            Self::Amber => Some(Rgb::new(0xf5, 0x9e, 0x0b)),
            Self::Rose => Some(Rgb::new(0xf4, 0x3f, 0x5e)),
            Self::Violet => Some(Rgb::new(0xa8, 0x55, 0xf7)),
            Self::Pink => Some(Rgb::new(0xec, 0x48, 0x99)),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct StudioProfile {
    pub theme: StudioThemeId,
    pub accent: AccentOverride,
    pub show_top_bar: bool,
    pub show_sidebar: bool,
    pub show_status_bar: bool,
    pub show_pane_headers: bool,
    pub sidebar_width_px: f32,
    /// Sidebar collapsed to the slim icon rail (`sidebar_width_px` is kept for expand).
    pub sidebar_collapsed: bool,
    /// Folded sidebar section keys (`projects`, `threads`, `recent`, `views`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sidebar_folded: Vec<String>,
    pub font_size_px: f32,
    pub opacity: f32,
    /// Provider id last picked in the model dropdown (`jcode -p`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_provider: Option<String>,
    /// Model last picked in the model dropdown (`jcode -m`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_model: Option<String>,
    /// Reasoning effort last picked in the effort dropdown (`/effort <level>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_effort: Option<String>,
}

impl Default for StudioProfile {
    fn default() -> Self {
        Self {
            theme: StudioThemeId::T3Code,
            accent: AccentOverride::ThemeDefault,
            show_top_bar: true,
            show_sidebar: true,
            show_status_bar: true,
            show_pane_headers: false,
            sidebar_width_px: 192.0,
            sidebar_collapsed: false,
            sidebar_folded: Vec::new(),
            font_size_px: 11.25,
            opacity: 1.0,
            last_provider: None,
            last_model: None,
            last_effort: None,
        }
    }
}

impl StudioProfile {
    pub fn file_path() -> Option<PathBuf> {
        studio_config_dir().map(|dir| dir.join("studio.toml"))
    }

    pub fn load_or_default() -> Self {
        let Some(path) = Self::file_path() else {
            return Self::default();
        };
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        toml::from_str::<Self>(&raw).unwrap_or_default()
    }

    pub fn save(&self) -> Result<PathBuf, String> {
        let path = Self::file_path().ok_or_else(|| "No config directory found".to_string())?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let content = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&path, content).map_err(|e| e.to_string())?;
        Ok(path)
    }

    pub fn palette(&self) -> StudioPalette {
        let mut p = self.theme.palette();
        if let Some(accent) = self.accent.rgb() {
            p.accent = accent;
            p.border_focus = accent;
        }
        p
    }

    pub fn apply_to_ui_config(&self, config: &mut UiConfig) {
        let pal = self.palette();
        config.colors.primary.background = pal.pane_bg;
        config.colors.primary.foreground = pal.text_primary;
        config.colors.normal.black = pal.pane_bg;
        config.colors.normal.white = pal.text_primary;
        config.colors.normal.blue = pal.accent;
        config.colors.normal.cyan = pal.accent_alt;
        config.colors.normal.green = pal.success;
        config.colors.normal.yellow = pal.warning;
        config.colors.normal.red = pal.danger;
        config.window.opacity = Percentage::new(self.opacity.clamp(0.65, 1.0));
        config.font = config.font.clone().with_size(crossfont::Size::new(self.font_size_px.clamp(7.0, 28.0)));
    }
}
