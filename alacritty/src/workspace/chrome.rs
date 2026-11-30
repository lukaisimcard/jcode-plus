//! Shared T3-style chrome drawing helpers (rounded-look rects, outlines, hover state, git info).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::display::OverlayRect;
use crate::display::color::Rgb;
use crate::workspace::layout::PaneRect;
use crate::workspace::theme::StudioStyle;

/// Pixel width of `chars` monospace cells.
pub fn text_px(chars: usize, cell_w: f32) -> f32 {
    (chars as f32 * cell_w).round()
}

/// Push a plain filled rect.
pub fn fill(rects: &mut Vec<OverlayRect>, r: PaneRect, color: Rgb) {
    if r.width <= 0.0 || r.height <= 0.0 {
        return;
    }
    rects.push(OverlayRect { x: r.x, y: r.y, width: r.width, height: r.height, color, alpha: 1.0 });
}

/// Filled rect with its four 1px corners trimmed, giving a soft rounded look.
pub fn rounded_rect(rects: &mut Vec<OverlayRect>, r: PaneRect, color: Rgb) {
    let (x, y, w, h) = (r.x.round(), r.y.round(), r.width.round(), r.height.round());
    if w < 3.0 || h < 3.0 {
        fill(rects, PaneRect::new(x, y, w, h), color);
        return;
    }
    // Middle band spans full width, top/bottom rows are inset by 1px on each side.
    fill(rects, PaneRect::new(x + 1.0, y, w - 2.0, 1.0), color);
    fill(rects, PaneRect::new(x, y + 1.0, w, h - 2.0), color);
    fill(rects, PaneRect::new(x + 1.0, y + h - 1.0, w - 2.0, 1.0), color);
}

/// 1px rounded border with an inner fill.
pub fn rounded_outline(rects: &mut Vec<OverlayRect>, r: PaneRect, border: Rgb, inner: Rgb) {
    let (x, y, w, h) = (r.x.round(), r.y.round(), r.width.round(), r.height.round());
    rounded_rect(rects, PaneRect::new(x, y, w, h), border);
    if w > 2.0 && h > 2.0 {
        fill(rects, PaneRect::new(x + 1.0, y + 1.0, w - 2.0, h - 2.0), inner);
    }
}

/// 1px hollow frame (no fill), corners trimmed.
pub fn rounded_frame(rects: &mut Vec<OverlayRect>, r: PaneRect, color: Rgb) {
    let (x, y, w, h) = (r.x.round(), r.y.round(), r.width.round(), r.height.round());
    if w < 3.0 || h < 3.0 {
        return;
    }
    fill(rects, PaneRect::new(x + 1.0, y, w - 2.0, 1.0), color);
    fill(rects, PaneRect::new(x + 1.0, y + h - 1.0, w - 2.0, 1.0), color);
    fill(rects, PaneRect::new(x, y + 1.0, 1.0, h - 2.0), color);
    fill(rects, PaneRect::new(x + w - 1.0, y + 1.0, 1.0, h - 2.0), color);
}

/// Whether the hover position lies inside `r`.
pub fn is_hover(hover: Option<(f32, f32)>, r: PaneRect) -> bool {
    hover.is_some_and(|(x, y)| r.contains(x, y))
}

/// Push a filled rect with `alpha`.
pub fn fill_a(rects: &mut Vec<OverlayRect>, r: PaneRect, color: Rgb, alpha: f32) {
    if r.width <= 0.0 || r.height <= 0.0 || alpha <= 0.0 {
        return;
    }
    rects.push(OverlayRect { x: r.x, y: r.y, width: r.width, height: r.height, color, alpha });
}

/// Max strips per gradient surface (frame cost cap).
pub const MAX_GRADIENT_STEPS: u8 = 12;

/// Horizontal inset of each corner row for a stepped (pixel) corner of `radius` (0..=4).
fn corner_insets(radius: u8) -> &'static [f32] {
    match radius {
        0 => &[],
        1 => &[1.0],
        2 => &[2.0, 1.0],
        3 => &[3.0, 1.0, 1.0],
        _ => &[4.0, 2.0, 1.0, 1.0],
    }
}

/// Radius clamped so corners always fit in `w` x `h`.
fn fit_radius(radius: u8, w: f32, h: f32) -> u8 {
    let max = ((w.min(h) / 2.0).floor() as i32 - 1).clamp(0, 4) as u8;
    radius.min(max)
}

/// Draw a shape with stepped rounded corners whose color varies top to bottom.
///
/// Corner rows are emitted individually (with their own color), the body as at most `steps`
/// horizontal strips. `round_top`/`round_bottom` select which corners are trimmed.
#[allow(clippy::too_many_arguments)]
fn shaped_gradient(
    rects: &mut Vec<OverlayRect>,
    r: PaneRect,
    top: Rgb,
    bottom: Rgb,
    steps: u8,
    radius: u8,
    alpha: f32,
    round_top: bool,
    round_bottom: bool,
) {
    let (x, y, w, h) = (r.x.round(), r.y.round(), r.width.round(), r.height.round());
    if w <= 0.0 || h <= 0.0 || alpha <= 0.0 {
        return;
    }
    let radius = fit_radius(radius, w, h);
    let insets = corner_insets(radius);
    let k = insets.len() as f32;
    let color_at = |row: f32| {
        let t = if h > 1.0 { row / (h - 1.0) } else { 0.0 };
        mix(top, bottom, t)
    };
    let mut body_top = y;
    let mut body_bottom = y + h;
    if round_top {
        for (i, inset) in insets.iter().enumerate() {
            let row = i as f32;
            fill_a(rects, PaneRect::new(x + inset, y + row, w - 2.0 * inset, 1.0), color_at(row), alpha);
        }
        body_top += k;
    }
    if round_bottom {
        for (i, inset) in insets.iter().enumerate() {
            let row = h - 1.0 - i as f32;
            fill_a(rects, PaneRect::new(x + inset, y + row, w - 2.0 * inset, 1.0), color_at(row), alpha);
        }
        body_bottom -= k;
    }
    let body_h = body_bottom - body_top;
    if body_h <= 0.0 {
        return;
    }
    let steps = (steps.clamp(1, MAX_GRADIENT_STEPS) as f32).min(body_h).max(1.0) as usize;
    let mut sy = body_top;
    for i in 0..steps {
        let ey = if i + 1 == steps {
            body_bottom
        } else {
            (body_top + body_h * (i + 1) as f32 / steps as f32).round()
        };
        if ey > sy {
            let mid = (sy + ey) * 0.5 - y;
            fill_a(rects, PaneRect::new(x, sy, w, ey - sy), color_at(mid), alpha);
        }
        sy = ey;
    }
}

/// Vertical gradient from `top` to `bottom` drawn as at most `steps` horizontal strips.
pub fn vertical_gradient(
    rects: &mut Vec<OverlayRect>,
    r: PaneRect,
    top: Rgb,
    bottom: Rgb,
    steps: u8,
    alpha: f32,
) {
    shaped_gradient(rects, r, top, bottom, steps, 0, alpha, false, false);
}

/// Filled rect with stepped rounded corners of `radius` (1..=4).
pub fn rounded_rect_r(rects: &mut Vec<OverlayRect>, r: PaneRect, color: Rgb, alpha: f32, radius: u8) {
    shaped_gradient(rects, r, color, color, 1, radius, alpha, true, true);
}

/// Rounded rect filled with a vertical gradient.
#[allow(clippy::too_many_arguments)]
pub fn rounded_gradient(
    rects: &mut Vec<OverlayRect>,
    r: PaneRect,
    top: Rgb,
    bottom: Rgb,
    steps: u8,
    radius: u8,
    alpha: f32,
) {
    shaped_gradient(rects, r, top, bottom, steps, radius, alpha, true, true);
}

/// 1px hollow frame with stepped rounded corners of `radius`.
pub fn rounded_frame_r(rects: &mut Vec<OverlayRect>, r: PaneRect, color: Rgb, alpha: f32, radius: u8) {
    let (x, y, w, h) = (r.x.round(), r.y.round(), r.width.round(), r.height.round());
    if w < 3.0 || h < 3.0 {
        return;
    }
    let insets = corner_insets(fit_radius(radius, w, h).max(1));
    let k = insets.len() as f32;
    // Top and bottom edges.
    fill_a(rects, PaneRect::new(x + insets[0], y, w - 2.0 * insets[0], 1.0), color, alpha);
    fill_a(rects, PaneRect::new(x + insets[0], y + h - 1.0, w - 2.0 * insets[0], 1.0), color, alpha);
    // Side edges between the corners.
    fill_a(rects, PaneRect::new(x, y + k, 1.0, h - 2.0 * k), color, alpha);
    fill_a(rects, PaneRect::new(x + w - 1.0, y + k, 1.0, h - 2.0 * k), color, alpha);
    // Corner steps: row i spans from its inset up to the previous row's inset.
    for i in 1..insets.len() {
        let inset = insets[i];
        let run = (insets[i - 1] - inset).max(1.0);
        for row in [y + i as f32, y + h - 1.0 - i as f32] {
            fill_a(rects, PaneRect::new(x + inset, row, run, 1.0), color, alpha);
            fill_a(rects, PaneRect::new(x + w - inset - run, row, run, 1.0), color, alpha);
        }
    }
}

/// Glossy glass button: gradient body at `alpha`, 1px rounded border, white gloss over the
/// upper ~45% (`style.gloss_alpha`) and a 1px inner light edge (`style.edge_alpha`).
#[allow(clippy::too_many_arguments)]
pub fn glossy_button(
    rects: &mut Vec<OverlayRect>,
    r: PaneRect,
    top: Rgb,
    bottom: Rgb,
    alpha: f32,
    border: Rgb,
    border_alpha: f32,
    style: &StudioStyle,
) {
    let (x, y, w, h) = (r.x.round(), r.y.round(), r.width.round(), r.height.round());
    if w < 4.0 || h < 4.0 {
        fill_a(rects, PaneRect::new(x, y, w, h), bottom, alpha);
        return;
    }
    let radius = style.radius;
    let steps = (style.gradient_steps / 2).max(2);
    // Body (inset 1px), then the frame around it so no rects overlap under alpha.
    let body = PaneRect::new(x + 1.0, y + 1.0, w - 2.0, h - 2.0);
    if top == bottom {
        rounded_rect_r(rects, body, top, alpha, radius.saturating_sub(1));
    } else {
        rounded_gradient(rects, body, top, bottom, steps, radius.saturating_sub(1), alpha);
    }
    rounded_frame_r(rects, PaneRect::new(x, y, w, h), border, border_alpha, radius);
    // Gloss over the upper ~45% (brightest at the top), rounded only at the top.
    let white = style.highlight;
    if style.gloss_alpha > 0.0 {
        let gloss_h = ((h - 2.0) * 0.45).round().max(1.0);
        let gloss = PaneRect::new(x + 1.0, y + 1.0, w - 2.0, gloss_h);
        let fade = mix(white, top, 0.25);
        shaped_gradient(rects, gloss, white, fade, 2, radius.saturating_sub(1), style.gloss_alpha, true, false);
    }
    // Crisp inner light edge.
    let inset = corner_insets(fit_radius(radius, w, h)).first().copied().unwrap_or(1.0);
    fill_a(rects, PaneRect::new(x + inset, y + 1.0, w - 2.0 * inset, 1.0), white, style.edge_alpha);
}

/// Interaction state of a glass button.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlassState {
    Idle,
    Hover,
    Active,
    Primary,
}

/// Theme-driven glass button: picks fill, alpha and border from `style` for `state`.
/// Idle buttons of ghost-style themes (`button_alpha == 0`) draw nothing.
pub fn glass_button(rects: &mut Vec<OverlayRect>, r: PaneRect, state: GlassState, style: &StudioStyle) {
    let s = style;
    let (top, bottom, alpha, border, border_alpha) = match state {
        GlassState::Idle => (s.button_top, s.button_bottom, s.button_alpha, s.outer_border, s.outer_border_alpha),
        GlassState::Hover => (s.hover_top, s.hover_bottom, s.hover_alpha, s.active_border, s.active_border_alpha * 0.6),
        GlassState::Active => (s.active_top, s.active_bottom, s.active_alpha, s.active_border, s.active_border_alpha),
        GlassState::Primary => (s.primary_top, s.primary_bottom, s.primary_alpha, s.active_border, s.active_border_alpha),
    };
    if alpha <= 0.0 {
        return;
    }
    glossy_button(rects, r, top, bottom, alpha, border, border_alpha, s);
}

/// Glass panel: semi-transparent tinted fill, light top highlight line and a soft border.
#[allow(clippy::too_many_arguments)]
pub fn glass_panel(
    rects: &mut Vec<OverlayRect>,
    r: PaneRect,
    tint_top: Rgb,
    tint_bottom: Rgb,
    border: Rgb,
    style: &StudioStyle,
    alpha: f32,
) {
    let (x, y, w, h) = (r.x.round(), r.y.round(), r.width.round(), r.height.round());
    if w < 4.0 || h < 4.0 {
        return;
    }
    let radius = style.radius;
    let body = PaneRect::new(x + 1.0, y + 1.0, w - 2.0, h - 2.0);
    rounded_gradient(rects, body, tint_top, tint_bottom, style.gradient_steps, radius.saturating_sub(1), alpha);
    rounded_frame_r(rects, PaneRect::new(x, y, w, h), border, alpha.max(0.85), radius);
    let inset = corner_insets(fit_radius(radius, w, h)).first().copied().unwrap_or(1.0);
    fill_a(rects, PaneRect::new(x + inset, y + 1.0, w - 2.0 * inset, 1.0), style.highlight, style.edge_alpha);
}

/// Glossy glass bar (top bar, status bar, pane header): gradient body at `alpha`, gloss over
/// the upper half, an inner light edge and a dark outer edge line (bottom or top).
#[allow(clippy::too_many_arguments)]
pub fn glossy_bar(
    rects: &mut Vec<OverlayRect>,
    r: PaneRect,
    top: Rgb,
    bottom: Rgb,
    edge_at_bottom: bool,
    style: &StudioStyle,
    alpha: f32,
) {
    let (x, y, w, h) = (r.x.round(), r.y.round(), r.width.round(), r.height.round());
    if w <= 0.0 || h < 3.0 {
        return;
    }
    let body = if edge_at_bottom {
        PaneRect::new(x, y, w, h - 1.0)
    } else {
        PaneRect::new(x, y + 1.0, w, h - 1.0)
    };
    vertical_gradient(rects, body, top, bottom, style.gradient_steps, alpha);
    if style.gloss_alpha > 0.0 {
        let gloss = PaneRect::new(x, body.y + 1.0, w, (body.height * 0.48).round() - 1.0);
        let fade = mix(style.highlight, top, 0.4);
        vertical_gradient(rects, gloss, style.highlight, fade, 2, style.gloss_alpha);
    }
    fill_a(rects, PaneRect::new(x, body.y, w, 1.0), style.highlight, style.edge_alpha);
    let edge_y = if edge_at_bottom { y + h - 1.0 } else { y };
    fill_a(rects, PaneRect::new(x, edge_y, w, 1.0), style.outer_border, style.outer_border_alpha);
}

/// Soft round "bubble" orb (Frutiger Aero decoration): stacked rows approximating a disc
/// (about one rect per 2px row) plus a small white specular highlight.
pub fn bubble(rects: &mut Vec<OverlayRect>, cx: f32, cy: f32, d: f32, color: Rgb, alpha: f32) {
    let d = d.round().clamp(4.0, 24.0);
    let rad = d / 2.0;
    let rows = (d / 2.0).ceil() as usize;
    let row_h = d / rows as f32;
    let white = Rgb::new(0xff, 0xff, 0xff);
    for i in 0..rows {
        let yc = -rad + (i as f32 + 0.5) * row_h;
        let half = (rad * rad - yc * yc).max(0.0).sqrt();
        let c = mix(mix(color, white, 0.5), color, i as f32 / rows as f32);
        let ry = (cy - rad + i as f32 * row_h).round();
        fill_a(rects, PaneRect::new((cx - half).round(), ry, (half * 2.0).round(), row_h.ceil()), c, alpha);
    }
    let hs = (d * 0.3).round().max(1.0);
    let spec = PaneRect::new((cx - rad * 0.5).round(), (cy - rad * 0.65).round(), hs, (hs * 0.6).round().max(1.0));
    fill_a(rects, spec, white, (alpha * 0.9).min(1.0));
}

/// Linear blend between two colors (`t` = 0 gives `a`).
pub fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let ch = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round().clamp(0.0, 255.0) as u8;
    Rgb::new(ch(a.r, b.r), ch(a.g, b.g), ch(a.b, b.b))
}

/// Clip a string to at most `max` chars, appending `..` when cut.
pub fn ellipsize(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    if max <= 2 {
        return s.chars().take(max).collect();
    }
    let mut out: String = s.chars().take(max - 2).collect();
    out.push_str("..");
    out
}

/// Cached `git rev-parse --abbrev-ref HEAD` lookup for the status bar. `git` runs on a
/// background thread so the render thread never waits for it.
#[derive(Debug, Default)]
pub struct GitBranchCache {
    dir: Option<PathBuf>,
    checked: Option<Instant>,
    /// `(dir, branch)` written by the lookup thread.
    result: Arc<Mutex<Option<(PathBuf, Option<String>)>>>,
    in_flight: Arc<std::sync::atomic::AtomicBool>,
}

impl GitBranchCache {
    const TTL: Duration = Duration::from_secs(10);

    /// Last known branch for `dir`, refreshed in the background at most every 10 seconds.
    pub fn branch_for(&mut self, dir: &Path) -> Option<String> {
        use std::sync::atomic::Ordering;
        let stale = self.checked.is_none_or(|t| t.elapsed() > Self::TTL);
        let moved = self.dir.as_deref() != Some(dir);
        if (stale || moved) && !self.in_flight.swap(true, Ordering::AcqRel) {
            self.dir = Some(dir.to_path_buf());
            self.checked = Some(Instant::now());
            let (result, in_flight, dir) = (self.result.clone(), self.in_flight.clone(), dir.to_path_buf());
            let spawned = std::thread::Builder::new().name("jcode-plus-git-branch".into()).spawn(move || {
                let branch = read_git_branch(&dir);
                *result.lock().unwrap_or_else(|e| e.into_inner()) = Some((dir, branch));
                in_flight.store(false, Ordering::Release);
            });
            if spawned.is_err() {
                self.in_flight.store(false, Ordering::Release);
            }
        }
        let guard = self.result.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().filter(|(d, _)| d == dir).and_then(|(_, b)| b.clone())
    }
}

fn read_git_branch(dir: &Path) -> Option<String> {
    let mut cmd = Command::new("git");
    cmd.args(["rev-parse", "--abbrev-ref", "HEAD"]).current_dir(dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounded_rect_trims_corners() {
        let mut rects = Vec::new();
        rounded_rect(&mut rects, PaneRect::new(0.0, 0.0, 10.0, 6.0), Rgb::new(1, 2, 3));
        assert_eq!(rects.len(), 3);
        assert_eq!(rects[0].x, 1.0);
        assert_eq!(rects[0].width, 8.0);
        assert_eq!(rects[1].height, 4.0);
    }

    #[test]
    fn ellipsize_and_mix() {
        assert_eq!(ellipsize("abcdef", 4), "ab..");
        assert_eq!(ellipsize("abc", 4), "abc");
        let m = mix(Rgb::new(0, 0, 0), Rgb::new(200, 100, 50), 0.5);
        assert_eq!((m.r, m.g, m.b), (100, 50, 25));
    }

    #[test]
    fn vertical_gradient_strips_cover_rect_and_interpolate() {
        let mut rects = Vec::new();
        let (top, bottom) = (Rgb::new(0, 0, 0), Rgb::new(200, 100, 0));
        vertical_gradient(&mut rects, PaneRect::new(0.0, 10.0, 50.0, 40.0), top, bottom, 8, 1.0);
        assert_eq!(rects.len(), 8);
        // Strips tile the rect exactly, top to bottom, with no gaps.
        let mut y = 10.0;
        for r in &rects {
            assert_eq!(r.y, y);
            assert_eq!(r.width, 50.0);
            y += r.height;
        }
        assert_eq!(y, 50.0);
        // Colors increase monotonically from `top` toward `bottom`.
        assert!(rects.windows(2).all(|w| w[0].color.r < w[1].color.r));
        assert!(rects[0].color.r < 30 && rects[7].color.r > 170);
    }

    #[test]
    fn gradient_steps_are_capped() {
        let mut rects = Vec::new();
        let c = Rgb::new(1, 1, 1);
        vertical_gradient(&mut rects, PaneRect::new(0.0, 0.0, 10.0, 400.0), c, c, 200, 1.0);
        assert_eq!(rects.len(), MAX_GRADIENT_STEPS as usize);
        rects.clear();
        // Never more strips than pixel rows.
        vertical_gradient(&mut rects, PaneRect::new(0.0, 0.0, 10.0, 3.0), c, c, 10, 1.0);
        assert_eq!(rects.len(), 3);
    }

    #[test]
    fn rounded_r4_trims_stepped_corners() {
        let mut rects = Vec::new();
        rounded_rect_r(&mut rects, PaneRect::new(0.0, 0.0, 40.0, 20.0), Rgb::new(1, 2, 3), 1.0, 4);
        // 4 top rows + 4 bottom rows + 1 body.
        assert_eq!(rects.len(), 9);
        assert_eq!(rects[0].x, 4.0);
        assert_eq!(rects[0].width, 32.0);
        assert_eq!(rects[3].x, 1.0);
        // Tiny rects fall back to smaller radii.
        rects.clear();
        rounded_rect_r(&mut rects, PaneRect::new(0.0, 0.0, 6.0, 6.0), Rgb::new(1, 2, 3), 1.0, 4);
        assert!(rects.iter().all(|r| r.width > 0.0));
    }

    #[test]
    fn glossy_button_is_bounded_and_cheap() {
        for style in [StudioStyle::AERO, StudioStyle::FRUTIGER] {
            let mut rects = Vec::new();
            let r = PaneRect::new(10.0, 10.0, 120.0, 26.0);
            glass_button(&mut rects, r, GlassState::Active, &style);
            assert!(!rects.is_empty() && rects.len() <= 40, "{} rects", rects.len());
            for q in &rects {
                assert!(q.x >= 10.0 && q.y >= 10.0, "{q:?}");
                assert!(q.x + q.width <= 130.0 && q.y + q.height <= 36.0, "{q:?}");
            }
            // Gloss is translucent white over the upper part.
            assert!(rects.iter().any(|q| q.alpha < 1.0 && q.y < 22.0 && q.color == style.highlight));
        }
        // Aero idle buttons are ghosts: nothing drawn until hovered.
        let mut rects = Vec::new();
        glass_button(&mut rects, PaneRect::new(0.0, 0.0, 60.0, 20.0), GlassState::Idle, &StudioStyle::AERO);
        assert!(rects.is_empty());
    }
}
