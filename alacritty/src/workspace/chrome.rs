//! Shared T3-style chrome drawing helpers (rounded-look rects, outlines, hover state, git info).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use crate::display::OverlayRect;
use crate::display::color::Rgb;
use crate::workspace::layout::PaneRect;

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

/// Cached `git rev-parse --abbrev-ref HEAD` lookup for the status bar.
#[derive(Debug, Default)]
pub struct GitBranchCache {
    dir: Option<PathBuf>,
    branch: Option<String>,
    checked: Option<Instant>,
}

impl GitBranchCache {
    const TTL: Duration = Duration::from_secs(10);

    /// Current branch for `dir`, refreshing at most every 10 seconds.
    pub fn branch_for(&mut self, dir: &Path) -> Option<&str> {
        let stale = self.checked.is_none_or(|t| t.elapsed() > Self::TTL);
        if stale || self.dir.as_deref() != Some(dir) {
            self.dir = Some(dir.to_path_buf());
            self.checked = Some(Instant::now());
            self.branch = read_git_branch(dir);
        }
        self.branch.as_deref()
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
}
