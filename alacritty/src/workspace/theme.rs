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
    /// Windows 7 Aero Glass (graphite tint): neutral dark-gray glass chrome over a blurred
    /// desktop, near-black panes.
    Aero,
    /// Frutiger Aero: bright sky glass, glossy aqua and lime, bubbles.
    FrutigerAero,
}

impl StudioThemeId {
    pub const ALL: [Self; 9] = [
        Self::T3Code,
        Self::OnyxBlack,
        Self::T3Obsidian,
        Self::MidnightSlate,
        Self::EmeraldStudio,
        Self::WarmEmber,
        Self::DaylightStudio,
        Self::Aero,
        Self::FrutigerAero,
    ];

    pub fn next(self) -> Self {
        match self {
            Self::T3Code => Self::OnyxBlack,
            Self::OnyxBlack => Self::T3Obsidian,
            Self::T3Obsidian => Self::MidnightSlate,
            Self::MidnightSlate => Self::EmeraldStudio,
            Self::EmeraldStudio => Self::WarmEmber,
            Self::WarmEmber => Self::DaylightStudio,
            Self::DaylightStudio => Self::Aero,
            Self::Aero => Self::FrutigerAero,
            Self::FrutigerAero => Self::T3Code,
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
            Self::Aero => "Aero Glass",
            Self::FrutigerAero => "Frutiger Aero",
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
                style: StudioStyle::FLAT,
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
                style: StudioStyle::FLAT,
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
                style: StudioStyle::FLAT,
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
                style: StudioStyle::FLAT,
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
                style: StudioStyle::FLAT,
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
                style: StudioStyle::FLAT,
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
                style: StudioStyle::FLAT,
            },
            Self::Aero => StudioPalette {
                window_bg: Rgb::new(0x1e, 0x1e, 0x1e),
                sidebar_bg: Rgb::new(0x1a, 0x1a, 0x1a),
                topbar_bg: Rgb::new(0x24, 0x24, 0x24),
                statusbar_bg: Rgb::new(0x22, 0x22, 0x22),
                pane_bg: Rgb::new(0x14, 0x14, 0x14),
                pane_header_bg: Rgb::new(0x20, 0x20, 0x20),
                pill_bg: Rgb::new(0x1c, 0x1c, 0x1c),
                pill_active_bg: Rgb::new(0x2e, 0x2e, 0x2e),
                border: Rgb::new(0x30, 0x30, 0x30),
                border_focus: Rgb::new(0x5a, 0x5a, 0x5a),
                text_primary: Rgb::new(0xe4, 0xe4, 0xe4),
                text_muted: Rgb::new(0x8c, 0x8c, 0x8c),
                accent: Rgb::new(0xb4, 0xb4, 0xb4),
                accent_alt: Rgb::new(0x9a, 0xa4, 0xa8),
                success: Rgb::new(0x8c, 0xc0, 0x8c),
                warning: Rgb::new(0xd4, 0xb4, 0x6c),
                danger: Rgb::new(0xd8, 0x76, 0x76),
                is_light: false,
                style: StudioStyle::AERO,
            },
            Self::FrutigerAero => StudioPalette {
                window_bg: Rgb::new(0xc4, 0xe4, 0xf8),
                sidebar_bg: Rgb::new(0xe2, 0xf2, 0xfc),
                topbar_bg: Rgb::new(0x86, 0xc8, 0xf0),
                statusbar_bg: Rgb::new(0xd4, 0xec, 0xfa),
                pane_bg: Rgb::new(0xf4, 0xfa, 0xfe),
                pane_header_bg: Rgb::new(0xd2, 0xea, 0xfa),
                pill_bg: Rgb::new(0xf4, 0xfa, 0xff),
                pill_active_bg: Rgb::new(0xbf, 0xe4, 0xfb),
                border: Rgb::new(0x8c, 0xbc, 0xdf),
                border_focus: Rgb::new(0x1c, 0x8c, 0xdc),
                text_primary: Rgb::new(0x0b, 0x25, 0x40),
                text_muted: Rgb::new(0x35, 0x5f, 0x82),
                accent: Rgb::new(0x00, 0x78, 0xc8),
                accent_alt: Rgb::new(0x00, 0x87, 0x9a),
                success: Rgb::new(0x3b, 0x8f, 0x1a),
                warning: Rgb::new(0xb0, 0x6c, 0x00),
                danger: Rgb::new(0xc6, 0x2f, 0x37),
                is_light: true,
                style: StudioStyle::FRUTIGER,
            },
        }
    }
}

/// Material/shape knobs layered on top of a palette. Flat themes keep every knob off, so
/// chrome renders exactly as before; glossy themes switch to gradients, gloss and glass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StudioStyle {
    /// Master switch: gradients, gloss highlights, glass buttons, transparent text cells.
    pub glossy: bool,
    /// Corner radius level for cards/buttons (1 = trimmed corners, up to 4).
    pub radius: u8,
    /// Number of strips per gradient surface (kept small for frame cost).
    pub gradient_steps: u8,
    /// Top bar (and focused pane header) glass gradient + alpha.
    pub bar_top: Rgb,
    pub bar_bottom: Rgb,
    pub bar_alpha: f32,
    /// Bottom status bar gradient (uses `bar_alpha`).
    pub status_top: Rgb,
    pub status_bottom: Rgb,
    /// Sidebar panel gradient + alpha.
    pub side_top: Rgb,
    pub side_bottom: Rgb,
    pub side_alpha: f32,
    /// Idle button body (`button_alpha` 0 = ghost button, drawn only on hover).
    pub button_top: Rgb,
    pub button_bottom: Rgb,
    pub button_alpha: f32,
    /// Hovered button glass fill.
    pub hover_top: Rgb,
    pub hover_bottom: Rgb,
    pub hover_alpha: f32,
    /// Selected/active button glass fill and its light border.
    pub active_top: Rgb,
    pub active_bottom: Rgb,
    pub active_alpha: f32,
    pub active_border: Rgb,
    pub active_border_alpha: f32,
    /// Primary action (e.g. New Thread) fill.
    pub primary_top: Rgb,
    pub primary_bottom: Rgb,
    pub primary_alpha: f32,
    /// Text color on primary buttons.
    pub primary_text: Rgb,
    /// Dark outer border of bars/buttons.
    pub outer_border: Rgb,
    pub outer_border_alpha: f32,
    /// Alpha of the 1px inner light edge (white) along the top of bars/buttons/cards.
    pub edge_alpha: f32,
    /// Alpha of the white gloss over the upper half of bars/buttons.
    pub gloss_alpha: f32,
    /// Alpha of the canvas frame/gutter glass (lets the blurred desktop show through).
    pub glass_alpha: f32,
    /// Gloss/edge color and focused-card glow color.
    pub highlight: Rgb,
    pub glow: Rgb,
    /// Draw a 1px offset shadow under chrome text.
    pub text_shadow: bool,
    pub text_shadow_color: Rgb,
    /// Decorative bubbles (Frutiger only).
    pub bubbles: bool,
    /// Window background opacity used when the profile opacity is left at 100%.
    pub window_opacity: f32,
    /// Request real blur behind the window (DWM blur on Windows).
    pub window_blur: bool,
    /// Terminal cursor / selection colors (`None` keeps the user's config).
    pub cursor: Option<(Rgb, Rgb)>,
    pub selection: Option<(Rgb, Rgb)>,
    /// Bright ANSI colors and normal magenta tuned for the theme.
    pub bright: Option<[Rgb; 8]>,
    pub magenta: Option<Rgb>,
}

const BLACK: Rgb = Rgb::new(0, 0, 0);
const WHITE: Rgb = Rgb::new(0xff, 0xff, 0xff);

impl StudioStyle {
    pub const FLAT: Self = Self {
        glossy: false,
        radius: 1,
        gradient_steps: 1,
        bar_top: BLACK,
        bar_bottom: BLACK,
        bar_alpha: 1.0,
        status_top: BLACK,
        status_bottom: BLACK,
        side_top: BLACK,
        side_bottom: BLACK,
        side_alpha: 1.0,
        button_top: BLACK,
        button_bottom: BLACK,
        button_alpha: 0.0,
        hover_top: BLACK,
        hover_bottom: BLACK,
        hover_alpha: 0.0,
        active_top: BLACK,
        active_bottom: BLACK,
        active_alpha: 0.0,
        active_border: BLACK,
        active_border_alpha: 0.0,
        primary_top: BLACK,
        primary_bottom: BLACK,
        primary_alpha: 0.0,
        primary_text: WHITE,
        outer_border: BLACK,
        outer_border_alpha: 0.0,
        edge_alpha: 0.0,
        gloss_alpha: 0.0,
        glass_alpha: 1.0,
        highlight: WHITE,
        glow: WHITE,
        text_shadow: false,
        text_shadow_color: BLACK,
        bubbles: false,
        window_opacity: 1.0,
        window_blur: false,
        cursor: None,
        selection: None,
        bright: None,
        magenta: None,
    };

    /// Aero Glass, graphite tint: neutral dark-gray translucent chrome over DWM blur, faint
    /// gloss, thin light inner edge, dark outer border. No colored accents in the chrome.
    pub const AERO: Self = Self {
        glossy: true,
        radius: 3,
        gradient_steps: 8,
        bar_top: Rgb::new(0x2a, 0x2a, 0x2a),
        bar_bottom: Rgb::new(0x1e, 0x1e, 0x1e),
        bar_alpha: 0.74,
        status_top: Rgb::new(0x26, 0x26, 0x26),
        status_bottom: Rgb::new(0x1e, 0x1e, 0x1e),
        side_top: Rgb::new(0x1a, 0x1a, 0x1a),
        side_bottom: Rgb::new(0x17, 0x17, 0x17),
        side_alpha: 0.96,
        button_top: Rgb::new(0x2a, 0x2a, 0x2a),
        button_bottom: Rgb::new(0x1e, 0x1e, 0x1e),
        button_alpha: 0.0,
        hover_top: WHITE,
        hover_bottom: WHITE,
        hover_alpha: 0.06,
        active_top: WHITE,
        active_bottom: WHITE,
        active_alpha: 0.11,
        active_border: WHITE,
        active_border_alpha: 0.18,
        primary_top: WHITE,
        primary_bottom: WHITE,
        primary_alpha: 0.10,
        primary_text: Rgb::new(0xe4, 0xe4, 0xe4),
        outer_border: BLACK,
        outer_border_alpha: 0.50,
        edge_alpha: 0.09,
        gloss_alpha: 0.06,
        glass_alpha: 0.74,
        highlight: WHITE,
        glow: Rgb::new(0x5a, 0x5a, 0x5a),
        text_shadow: true,
        text_shadow_color: Rgb::new(0x05, 0x05, 0x05),
        bubbles: false,
        window_opacity: 0.95,
        window_blur: true,
        cursor: Some((Rgb::new(0x12, 0x12, 0x12), Rgb::new(0xd0, 0xd0, 0xd0))),
        selection: Some((Rgb::new(0xf0, 0xf0, 0xf0), Rgb::new(0x3c, 0x3c, 0x3c))),
        bright: None,
        magenta: None,
    };

    /// Frutiger Aero: bright sky glass, glossy white pills, lime primary, bubbles.
    pub const FRUTIGER: Self = Self {
        glossy: true,
        radius: 4,
        gradient_steps: 10,
        bar_top: Rgb::new(0xc6, 0xe9, 0xfc),
        bar_bottom: Rgb::new(0x4c, 0xa6, 0xe4),
        bar_alpha: 0.80,
        status_top: Rgb::new(0xef, 0xf8, 0xfe),
        status_bottom: Rgb::new(0xb6, 0xdc, 0xf5),
        side_top: Rgb::new(0xee, 0xf8, 0xfe),
        side_bottom: Rgb::new(0xc2, 0xe3, 0xf7),
        side_alpha: 0.80,
        button_top: Rgb::new(0xfc, 0xfe, 0xff),
        button_bottom: Rgb::new(0xc4, 0xe5, 0xfa),
        button_alpha: 1.0,
        hover_top: Rgb::new(0xfc, 0xfe, 0xff),
        hover_bottom: Rgb::new(0xa8, 0xdc, 0xfb),
        hover_alpha: 1.0,
        active_top: Rgb::new(0xfc, 0xfe, 0xff),
        active_bottom: Rgb::new(0x9a, 0xd4, 0xf8),
        active_alpha: 1.0,
        active_border: Rgb::new(0x1c, 0x8c, 0xdc),
        active_border_alpha: 1.0,
        primary_top: Rgb::new(0xb4, 0xe8, 0x6e),
        primary_bottom: Rgb::new(0x5a, 0xa8, 0x24),
        primary_alpha: 1.0,
        primary_text: Rgb::new(0x0d, 0x33, 0x05),
        outer_border: Rgb::new(0x5c, 0x9c, 0xcc),
        outer_border_alpha: 1.0,
        edge_alpha: 0.75,
        gloss_alpha: 0.38,
        glass_alpha: 0.80,
        highlight: WHITE,
        glow: Rgb::new(0x9a, 0xe0, 0xff),
        text_shadow: true,
        text_shadow_color: Rgb::new(0xf4, 0xfb, 0xff),
        bubbles: true,
        window_opacity: 0.92,
        window_blur: true,
        cursor: Some((WHITE, Rgb::new(0x00, 0xa2, 0xe8))),
        selection: Some((Rgb::new(0x0b, 0x25, 0x40), Rgb::new(0xa8, 0xd8, 0xf8))),
        bright: Some([
            Rgb::new(0x6a, 0x86, 0xa0),
            Rgb::new(0xd8, 0x3a, 0x44),
            Rgb::new(0x4c, 0xa0, 0x2a),
            Rgb::new(0xc2, 0x80, 0x00),
            Rgb::new(0x1c, 0x8c, 0xdc),
            Rgb::new(0x9a, 0x4c, 0xc8),
            Rgb::new(0x00, 0x9e, 0xb4),
            Rgb::new(0x23, 0x41, 0x5e),
        ]),
        magenta: Some(Rgb::new(0x8a, 0x3f, 0xb8)),
    };
}

impl Default for StudioStyle {
    fn default() -> Self {
        Self::FLAT
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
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
    /// Material/shape layer (gradients, gloss, glass). `StudioStyle::FLAT` for flat themes.
    pub style: StudioStyle,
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

/// Chrome rendering style (Settings "UI Style"). `Classic` is the original high-contrast
/// look; `Soft` (default) derives a calmer chrome from the same theme palette: lifted,
/// desaturated surfaces, off-white text, muted accents and subtler borders. Terminal pane
/// colors are never affected (see `StudioProfile::base_palette`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum UiStyle {
    Classic,
    #[default]
    Soft,
}

impl UiStyle {
    pub const ALL: [Self; 2] = [Self::Classic, Self::Soft];

    pub fn next(self) -> Self {
        match self {
            Self::Classic => Self::Soft,
            Self::Soft => Self::Classic,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Classic => "Classic",
            Self::Soft => "Soft",
        }
    }

    /// Apply this style to a theme palette (identity for `Classic`).
    pub fn apply(self, p: StudioPalette) -> StudioPalette {
        match self {
            Self::Classic => p,
            Self::Soft => soften(p),
        }
    }
}

/// Terminal pane look (Settings "Terminal Look"). `Classic` is the original terminal;
/// `Soft` (default) is easier on the eyes: off-white text, calmer and less saturated ANSI
/// colors, muted truecolor output from TUIs like jcode, extra line spacing and roomier
/// padding around the grid. The terminal background is kept so panes stay seamless.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TerminalLook {
    Classic,
    #[default]
    Soft,
}

impl TerminalLook {
    pub fn next(self) -> Self {
        match self {
            Self::Classic => Self::Soft,
            Self::Soft => Self::Classic,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Classic => "Classic",
            Self::Soft => "Soft",
        }
    }

    /// Inner padding (x, y) between a pane's border and its terminal grid, in pixels.
    pub fn padding(self) -> (f32, f32) {
        match self {
            Self::Classic => (6.0, 4.0),
            Self::Soft => (14.0, 10.0),
        }
    }

    /// Extra pixels of line height (glyphs stay vertically centered).
    pub fn line_gap(self) -> i8 {
        match self {
            Self::Classic => 0,
            Self::Soft => 2,
        }
    }
}

/// Calm terminal colors: off-white foreground, desaturated ANSI hues kept readable
/// (WCAG >= 4.5 for colors, >= 3.5 for bright black), background untouched.
pub fn soften_terminal(t: &mut crate::workspace::theme_custom::TermColors) {
    let (Some(bg), Some(fg)) = (t.background, t.foreground) else { return };
    let soft_fg = ensure_contrast(mix(fg, bg, 0.13), fg, &[bg], 8.0);
    t.foreground = Some(soft_fg);
    for (i, slot) in t.ansi.iter_mut().enumerate() {
        let Some(c) = *slot else { continue };
        *slot = Some(match i {
            0 => c,
            7 | 15 => ensure_contrast(mix(c, bg, 0.13), soft_fg, &[bg], 7.0),
            8 => ensure_contrast(desaturate(c, 0.3), soft_fg, &[bg], 3.5),
            _ => ensure_contrast(mix(desaturate(c, 0.25), bg, 0.06), soft_fg, &[bg], 4.5),
        });
    }
}

/// WCAG relative luminance.
pub fn luminance(c: Rgb) -> f32 {
    let ch = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * ch(c.r) + 0.7152 * ch(c.g) + 0.0722 * ch(c.b)
}

/// WCAG contrast ratio (1..21).
pub fn contrast(a: Rgb, b: Rgb) -> f32 {
    let (la, lb) = (luminance(a), luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

fn desaturate(c: Rgb, t: f32) -> Rgb {
    let g = (0.299 * c.r as f32 + 0.587 * c.g as f32 + 0.114 * c.b as f32).round() as u8;
    mix(c, Rgb::new(g, g, g), t)
}

/// Move `fg` toward `toward` until it reaches `min` contrast against every color in `bgs`.
fn ensure_contrast(fg: Rgb, toward: Rgb, bgs: &[Rgb], min: f32) -> Rgb {
    let ok = |c: Rgb| bgs.iter().all(|bg| contrast(c, *bg) >= min);
    (0..=20).map(|i| mix(fg, toward, i as f32 / 20.0)).find(|c| ok(*c)).unwrap_or(toward)
}

/// Calm "Soft" chrome derived from any theme palette. `pane_bg` (the terminal background)
/// is kept, and `window_bg` too when it matches it, so panes show no seams.
fn soften(p: StudioPalette) -> StudioPalette {
    let (base, ink_end) = if p.is_light {
        (Rgb::new(0xe9, 0xea, 0xed), Rgb::new(0x10, 0x12, 0x16))
    } else {
        (Rgb::new(0x1f, 0x21, 0x27), Rgb::new(0xf0, 0xf1, 0xf3))
    };
    let surf = |c: Rgb| desaturate(mix(c, base, if p.is_light { 0.35 } else { 0.42 }), 0.35);
    let mut s = p;
    if p.window_bg != p.pane_bg {
        s.window_bg = surf(p.window_bg);
    }
    s.sidebar_bg = surf(p.sidebar_bg);
    s.topbar_bg = surf(p.topbar_bg);
    s.statusbar_bg = surf(p.statusbar_bg);
    s.pane_header_bg = surf(p.pane_header_bg);
    s.pill_bg = surf(p.pill_bg);
    s.pill_active_bg = surf(p.pill_active_bg);
    s.border = mix(surf(p.border), s.topbar_bg, 0.4);
    s.border_focus = mix(desaturate(p.border_focus, 0.4), s.topbar_bg, 0.3);

    let bgs = [s.window_bg, s.sidebar_bg, s.topbar_bg, s.statusbar_bg, s.pane_header_bg, s.pill_bg, s.pill_active_bg];
    let text = mix(p.text_primary, s.sidebar_bg, 0.12);
    s.text_primary = ensure_contrast(text, ink_end, &bgs, 7.0);
    let muted = desaturate(p.text_muted, 0.3);
    s.text_muted = ensure_contrast(muted, s.text_primary, &bgs, 4.5);
    let soft_accent = |c: Rgb| {
        let c = mix(desaturate(c, 0.32), s.sidebar_bg, 0.1);
        ensure_contrast(c, s.text_primary, &bgs, 4.5)
    };
    s.accent = soft_accent(p.accent);
    s.accent_alt = soft_accent(p.accent_alt);
    s.success = soft_accent(p.success);
    s.warning = soft_accent(p.warning);
    s.danger = soft_accent(p.danger);

    let st = &mut s.style;
    if st.glossy {
        for c in [
            &mut st.bar_top,
            &mut st.bar_bottom,
            &mut st.status_top,
            &mut st.status_bottom,
            &mut st.side_top,
            &mut st.side_bottom,
            &mut st.button_top,
            &mut st.button_bottom,
            &mut st.hover_bottom,
            &mut st.active_bottom,
            &mut st.primary_top,
            &mut st.primary_bottom,
            &mut st.active_border,
            &mut st.outer_border,
        ] {
            *c = desaturate(*c, 0.3);
        }
        st.gloss_alpha *= 0.5;
        st.edge_alpha *= 0.6;
        st.outer_border_alpha *= 0.7;
        st.active_border_alpha *= 0.8;
        st.text_shadow = false;
    }
    s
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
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
    /// UI (chrome) base font size in points; the chrome draws at this times `ui_scale`.
    pub font_size_px: f32,
    /// Terminal pane font size (Ctrl +/- zoom). `None` follows `font_size_px` (old configs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terminal_font_pt: Option<f32>,
    /// Chrome scale (tab bar, sidebar, status bar, dropdowns, info panes), not terminal cells.
    pub ui_scale: f32,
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
    /// Chrome icon style (Settings "Icons"); older configs default to Symbols.
    pub icons: crate::workspace::icons::IconStyle,
    /// Chrome style (Settings "UI Style"): Soft (default) or Classic.
    pub ui_style: UiStyle,
    /// Terminal pane look (Settings "Terminal Look"): Soft (default) or Classic.
    pub terminal_look: TerminalLook,
    /// Keyboard shortcut overrides: action id -> chords ("Ctrl+Shift+T"); empty = unbound.
    /// Actions not listed use their defaults (Settings "Keyboard Shortcuts").
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub keybinds: crate::workspace::keybinds::Overrides,
    /// Reopen the saved workspace (windows, tabs, splits, jcode threads) on launch.
    pub restore_workspace: bool,
    /// Download new jcode+ releases in the background and install them on quit/restart.
    pub auto_update: bool,
    /// Notify (OS toast / in-window toast, urgency hint, unread dot) when a jcode turn of
    /// 10s or more finishes while its pane is not being watched.
    pub agent_notify: bool,
    /// Voice prompting (Settings > Voice rows).
    pub voice: crate::workspace::dictation::VoiceSettings,
    // --- Custom themes (workspace::theme_custom) ---
    /// Active user theme by name (`None` = the built-in `theme`). `theme` keeps the user
    /// theme's built-in root, so older builds still load a sensible preset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme_name: Option<String>,
    /// Resolved user theme (not saved; compares by name + revision).
    #[serde(skip)]
    pub custom: crate::workspace::theme_custom::ActiveTheme,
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
            terminal_font_pt: None,
            ui_scale: 1.0,
            opacity: 1.0,
            last_provider: None,
            last_model: None,
            last_effort: None,
            icons: crate::workspace::icons::IconStyle::Symbols,
            ui_style: UiStyle::default(),
            terminal_look: TerminalLook::default(),
            keybinds: Default::default(),
            restore_workspace: true,
            auto_update: true,
            agent_notify: true,
            voice: Default::default(),
            theme_name: None,
            custom: Default::default(),
        }
    }
}

impl StudioProfile {
    /// Selectable UI scale steps (Settings "UI Scale" cycle).
    pub const UI_SCALES: [f32; 6] = [0.8, 0.9, 1.0, 1.1, 1.25, 1.5];

    /// Terminal pane font size in points.
    pub fn terminal_pt(&self) -> f32 {
        self.terminal_font_pt.unwrap_or(self.font_size_px).clamp(6.0, 32.0)
    }

    /// Clamped UI scale (hand-edited studio.toml values stay sane).
    pub fn ui_scale(&self) -> f32 {
        if self.ui_scale.is_finite() { self.ui_scale.clamp(0.5, 2.0) } else { 1.0 }
    }

    /// Chrome font size in points.
    pub fn ui_font_pt(&self) -> f32 {
        (self.font_size_px.clamp(7.0, 28.0) * self.ui_scale()).clamp(5.0, 42.0)
    }

    /// Next UI scale step after the current one (wraps).
    pub fn next_ui_scale(&self) -> f32 {
        let cur = self.ui_scale();
        Self::UI_SCALES.iter().copied().find(|s| *s > cur + 0.001).unwrap_or(Self::UI_SCALES[0])
    }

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
        let mut profile = toml::from_str::<Self>(&raw).unwrap_or_default();
        crate::workspace::theme_custom::attach(&mut profile);
        profile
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

    /// Chrome palette: the theme palette with the selected `UiStyle` applied. All chrome
    /// colors route through here.
    pub fn palette(&self) -> StudioPalette {
        self.ui_style.apply(self.base_palette())
    }

    /// Theme palette without the UI style (drives terminal pane colors).
    pub fn base_palette(&self) -> StudioPalette {
        let mut p = match self.custom_def() {
            Some(def) => def.palette,
            None => self.theme.palette(),
        };
        if let Some(accent) = self.accent.rgb() {
            p.accent = accent;
            p.border_focus = accent;
        }
        p
    }

    /// Active user theme, if the profile names one that is loaded.
    pub fn custom_def(&self) -> Option<&crate::workspace::theme_custom::ThemeDef> {
        self.custom.def().filter(|_| self.theme_name.is_some())
    }

    /// Display name of the active theme (built-in or user).
    pub fn theme_label(&self) -> &str {
        match (self.custom_def(), &self.theme_name) {
            (Some(def), _) => &def.name,
            (None, Some(name)) => name,
            (None, None) => self.theme.name(),
        }
    }

    /// Switch to a built-in preset (drops any user theme).
    pub fn set_builtin_theme(&mut self, id: StudioThemeId) {
        self.theme = id;
        self.theme_name = None;
        self.custom = Default::default();
    }

    /// Switch to a user theme.
    pub fn set_custom_theme(&mut self, def: std::sync::Arc<crate::workspace::theme_custom::ThemeDef>) {
        self.theme = def.root;
        self.theme_name = Some(def.name.clone());
        self.custom = crate::workspace::theme_custom::ActiveTheme(Some(def));
    }

    pub fn apply_to_ui_config(&self, config: &mut UiConfig) {
        let pal = self.base_palette();
        config.window.opacity = Percentage::new(self.effective_opacity());
        config.window.blur = pal.style.window_blur;
        Self::apply_style_colors(&pal, self.custom_def(), self.terminal_look, config);
        config.font = config.font.clone().with_size(crossfont::Size::new(self.terminal_pt()));
        apply_line_gap(self.terminal_look.line_gap(), config);
        crate::display::content::SOFT_APP_COLORS
            .store(self.terminal_look == TerminalLook::Soft, std::sync::atomic::Ordering::Relaxed);
    }

    /// Window background opacity: the profile value, or the theme's glass level when the
    /// profile is left at 100%.
    pub fn effective_opacity(&self) -> f32 {
        let user = self.opacity.clamp(0.65, 1.0);
        let style = self.palette().style;
        if style.glossy && user >= 0.999 { style.window_opacity } else { user }
    }

    /// Terminal colors (primary, 16 ANSI, cursor, selection, search) from the palette and the
    /// theme's terminal table. Slots a theme leaves on `auto` drop back to stock only when
    /// they still hold a theme's value, so switching back to a flat theme restores the
    /// user's colors.
    fn apply_style_colors(
        pal: &StudioPalette,
        custom: Option<&crate::workspace::theme_custom::ThemeDef>,
        look: TerminalLook,
        config: &mut UiConfig,
    ) {
        use crate::workspace::theme_custom as tc;
        let term = custom.map_or_else(|| tc::TermColors::from_style(&pal.style), |d| d.term);
        let soft: &dyn Fn(&mut tc::TermColors) = &soften_terminal;
        tc::apply_terminal_look(pal, &term, config, (look == TerminalLook::Soft).then_some(soft));
        tc::apply_font(custom.and_then(|d| d.font_family.as_deref()), config);
    }
}

/// Add `gap` px of line height on top of the user's `font.offset.y`, with half of it as
/// glyph offset to keep text centered. The last applied result is remembered so a re-apply
/// (or a fresh config from disk) never stacks the gap twice.
fn apply_line_gap(gap: i8, config: &mut UiConfig) {
    static APPLIED: std::sync::Mutex<Option<(i8, i8, i8)>> = std::sync::Mutex::new(None);
    let mut applied = APPLIED.lock().unwrap_or_else(|e| e.into_inner());
    let (oy, gy) = (config.font.offset.y, config.font.glyph_offset.y);
    let (base_o, base_g) = match *applied {
        Some((ro, rg, prev)) if ro == oy && rg == gy => (oy - prev, gy - prev / 2),
        _ => (oy, gy),
    };
    config.font.offset.y = base_o.saturating_add(gap);
    config.font.glyph_offset.y = base_g.saturating_add(gap / 2);
    *applied = Some((config.font.offset.y, config.font.glyph_offset.y, gap));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_style_soft_is_calm_readable_and_classic_is_identity() {
        let old: StudioProfile = toml::from_str("").unwrap();
        assert_eq!(old.ui_style, UiStyle::Soft);
        for t in StudioThemeId::ALL {
            let base = t.palette();
            assert_eq!(UiStyle::Classic.apply(base), base, "{t:?}");
            let s = UiStyle::Soft.apply(base);
            assert_eq!(s.pane_bg, base.pane_bg, "{t:?} terminal bg untouched");
            for bg in [s.sidebar_bg, s.topbar_bg, s.statusbar_bg, s.pill_bg, s.pill_active_bg] {
                assert_ne!(bg, Rgb::new(0, 0, 0), "{t:?}");
                assert_ne!(bg, Rgb::new(0xff, 0xff, 0xff), "{t:?}");
                assert!(contrast(s.text_primary, bg) >= 7.0, "{t:?}");
                assert!(contrast(s.text_muted, bg) >= 4.5, "{t:?}");
                assert!(contrast(s.accent, bg) >= 4.5, "{t:?}");
            }
            assert!(contrast(s.text_primary, s.sidebar_bg) <= contrast(base.text_primary, base.sidebar_bg) + 0.01, "{t:?}");
        }
        let mut p = StudioProfile { ui_style: UiStyle::Classic, ..Default::default() };
        assert_eq!(p.palette(), p.base_palette());
        let text = toml::to_string_pretty(&p).unwrap();
        assert!(text.contains("ui_style = \"Classic\""));
        p.ui_style = p.ui_style.next();
        assert_eq!(toml::from_str::<StudioProfile>(&toml::to_string_pretty(&p).unwrap()).unwrap().ui_style, UiStyle::Soft);
    }

    #[test]
    fn terminal_look_soft_is_readable_and_classic_round_trips() {
        assert_eq!(toml::from_str::<StudioProfile>("").unwrap().terminal_look, TerminalLook::Soft);
        for t in StudioThemeId::ALL {
            let mut p = StudioProfile::default();
            p.set_builtin_theme(t);
            let mut q = p.clone();
            q.terminal_look = TerminalLook::Classic;

            let mut cfg = UiConfig::default();
            q.apply_to_ui_config(&mut cfg);
            let orig = cfg.clone();
            p.apply_to_ui_config(&mut cfg);
            let c = &cfg.colors;
            let bg = c.primary.background;
            assert_eq!(bg, orig.colors.primary.background, "{t:?} bg kept");
            assert!(contrast(c.primary.foreground, bg) >= 7.0, "{t:?}");
            assert!(contrast(c.primary.foreground, bg) <= contrast(orig.colors.primary.foreground, bg) + 0.01);
            for col in [c.normal.red, c.normal.green, c.normal.blue, c.bright.red, c.bright.cyan] {
                assert!(contrast(col, bg) >= 4.5 - 0.01 || col == c.primary.foreground, "{t:?} {col:?}");
            }
            assert_eq!(cfg.font.offset.y, orig.font.offset.y + 2);
            // Re-applying Soft is stable, and Classic restores everything exactly.
            let soft = cfg.clone();
            p.apply_to_ui_config(&mut cfg);
            assert_eq!(cfg.colors.bright.red, soft.colors.bright.red);
            assert_eq!(cfg.font.offset.y, soft.font.offset.y);
            q.apply_to_ui_config(&mut cfg);
            assert_eq!(cfg.colors.primary.foreground, orig.colors.primary.foreground, "{t:?}");
            assert_eq!(cfg.colors.bright.red, orig.colors.bright.red, "{t:?}");
            assert_eq!(cfg.colors.normal.magenta, orig.colors.normal.magenta, "{t:?}");
            assert_eq!(cfg.font.offset.y, orig.font.offset.y);
            assert_eq!(cfg.font.glyph_offset.y, orig.font.glyph_offset.y);
        }
        assert!(TerminalLook::Soft.padding().0 > TerminalLook::Classic.padding().0);
    }

    #[test]
    fn theme_cycle_visits_every_theme_once() {
        let mut seen = Vec::new();
        let mut t = StudioThemeId::default();
        for _ in 0..StudioThemeId::ALL.len() {
            assert!(!seen.contains(&t));
            seen.push(t);
            t = t.next();
        }
        assert_eq!(t, StudioThemeId::default());
        assert!(seen.contains(&StudioThemeId::Aero));
        assert_eq!(StudioThemeId::DaylightStudio.next(), StudioThemeId::Aero);
        assert_eq!(StudioThemeId::Aero.next(), StudioThemeId::FrutigerAero);
    }

    #[test]
    fn only_aero_themes_are_glossy_and_persist() {
        for t in StudioThemeId::ALL {
            let glossy = matches!(t, StudioThemeId::Aero | StudioThemeId::FrutigerAero);
            assert_eq!(t.palette().style.glossy, glossy, "{t:?}");
        }
        let profile = StudioProfile { theme: StudioThemeId::Aero, ..Default::default() };
        let raw = toml::to_string_pretty(&profile).unwrap();
        let back: StudioProfile = toml::from_str(&raw).unwrap();
        assert_eq!(back.theme, StudioThemeId::Aero);
        assert!(back.effective_opacity() < 1.0);
        assert_eq!(StudioProfile::default().effective_opacity(), 1.0);
    }

    #[test]
    fn old_studio_toml_loads_with_terminal_and_ui_defaults() {
        // A pre-split config: only font_size_px, no terminal_font_pt / ui_scale.
        let old = "theme = \"T3Code\"\nfont_size_px = 14.25\nopacity = 1.0\n";
        let p: StudioProfile = toml::from_str(old).unwrap();
        assert_eq!(p.terminal_font_pt, None);
        assert_eq!(p.terminal_pt(), 14.25, "terminal follows the old font size");
        assert_eq!(p.ui_scale, 1.0);
        assert_eq!(p.ui_font_pt(), 14.25);
        // Round trip keeps the split values.
        let split = StudioProfile { terminal_font_pt: Some(18.0), ui_scale: 1.25, ..p };
        let back: StudioProfile = toml::from_str(&toml::to_string_pretty(&split).unwrap()).unwrap();
        assert_eq!(back.terminal_pt(), 18.0);
        assert_eq!(back.ui_scale(), 1.25);
        assert_eq!(back.ui_font_pt(), 14.25 * 1.25);
        let mut cfg = UiConfig::default();
        back.apply_to_ui_config(&mut cfg);
        assert_eq!(cfg.font.size().as_pt(), 18.0, "config font is the terminal size");
    }

    #[test]
    fn ui_scale_clamps_and_cycles() {
        let mut p = StudioProfile::default();
        for bad in [0.0, -3.0, 9.0, f32::NAN, f32::INFINITY] {
            p.ui_scale = bad;
            assert!((0.5..=2.0).contains(&p.ui_scale()), "{bad}");
        }
        p.ui_scale = 1.0;
        let mut seen = vec![];
        for _ in 0..StudioProfile::UI_SCALES.len() {
            p.ui_scale = p.next_ui_scale();
            seen.push(p.ui_scale);
        }
        assert_eq!(seen, [1.1, 1.25, 1.5, 0.8, 0.9, 1.0]);
        p.terminal_font_pt = Some(100.0);
        assert_eq!(p.terminal_pt(), 32.0);
    }

    #[test]
    fn aero_is_neutral_dark_graphite() {
        let p = StudioThemeId::Aero.palette();
        let chroma = |c: Rgb| c.r.max(c.g).max(c.b) - c.r.min(c.g).min(c.b);
        for c in [p.window_bg, p.sidebar_bg, p.topbar_bg, p.statusbar_bg, p.pane_bg, p.border, p.text_primary] {
            assert!(chroma(c) <= 4, "{c:?} is tinted");
        }
        let s = p.style;
        for c in [s.bar_top, s.bar_bottom, s.side_top, s.hover_top, s.active_top, s.primary_top] {
            assert!(chroma(c) <= 4, "{c:?} is tinted");
        }
        assert!(p.pane_bg.r < 0x20 && s.bar_top.r < 0x30, "low luminance");
        assert!(s.gloss_alpha <= 0.08 && s.hover_alpha <= 0.08 && !s.bubbles);
    }

    #[test]
    fn switching_away_from_glossy_restores_terminal_colors() {
        let mut cfg = UiConfig::default();
        let stock_cursor = cfg.colors.cursor;
        let stock_bright = cfg.colors.bright.clone();
        for theme in [StudioThemeId::FrutigerAero, StudioThemeId::Aero] {
            let glossy = StudioProfile { theme, terminal_look: TerminalLook::Classic, ..Default::default() };
            glossy.apply_to_ui_config(&mut cfg);
            assert_ne!(cfg.colors.cursor, stock_cursor);
            assert!(cfg.window.blur);
        }
        // Frutiger's bright colors were dropped when switching to Aero (which keeps stock).
        assert_eq!(cfg.colors.bright, stock_bright);
        // Soft look on top of glossy, then back to Classic, still restores stock.
        StudioProfile { theme: StudioThemeId::FrutigerAero, ..Default::default() }.apply_to_ui_config(&mut cfg);
        assert_ne!(cfg.colors.bright, stock_bright);
        StudioProfile { terminal_look: TerminalLook::Classic, ..Default::default() }.apply_to_ui_config(&mut cfg);
        assert_eq!(cfg.colors.bright, stock_bright);
        StudioProfile::default().apply_to_ui_config(&mut cfg);
        assert_eq!(cfg.colors.cursor, stock_cursor);
        assert!(!cfg.window.blur);
        assert_eq!(cfg.window_opacity(), 1.0);
    }
}
