//! Copy inline terminal images (Kitty graphics) to the OS clipboard as real bitmaps.
//!
//! The image under the mouse (or the newest visible one in the focused terminal) is put on the
//! clipboard as `CF_DIBV5` (Windows synthesizes `CF_DIB`/`CF_BITMAP` from it) plus the registered
//! `PNG` format for alpha-aware apps. A PNG copy is also cached in the temp dir so the file can be
//! attached or opened elsewhere. Encoding and clipboard access run on a worker thread, the result
//! comes back as a workspace toast.
//!
//! Hit testing only uses the visible placement rectangles (viewport cell coordinates). It never
//! indexes the terminal grid, so mouse points outside the pane can not panic.

use std::path::PathBuf;
use std::sync::Arc;

use winit::event_loop::EventLoopProxy;
use winit::window::WindowId;

use alacritty_terminal::graphics::{KittyImageFrame, VisibleImagePlacement};
use alacritty_terminal::grid::Dimensions;

use crate::display::SizeInfo;
use crate::event::{Event, EventType};
use crate::workspace::{PaneKind, Workspace};

/// Image picked for copying.
#[derive(Clone, Debug)]
pub struct ImageCopy {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    /// Non-premultiplied RGBA8, `width * height * 4` bytes.
    pub rgba: Arc<Vec<u8>>,
}

impl From<&KittyImageFrame> for ImageCopy {
    fn from(frame: &KittyImageFrame) -> Self {
        Self { id: frame.id, width: frame.width, height: frame.height, rgba: Arc::clone(&frame.rgba) }
    }
}

/// Viewport cell `(col, line)` under pixel `(px, py)`, or `None` outside the pane's grid.
///
/// `origin` is the pane content origin in window pixels, `size` its terminal size info.
pub fn cell_at(px: f32, py: f32, origin: (f32, f32), size: &SizeInfo) -> Option<(usize, usize)> {
    let (cw, ch) = (size.cell_width(), size.cell_height());
    if !(cw > 0.0 && ch > 0.0) {
        return None;
    }
    let x = px - origin.0 - size.padding_x();
    let y = py - origin.1 - size.padding_y();
    if !(x >= 0.0 && y >= 0.0) {
        return None;
    }
    let col = (x / cw) as usize;
    let line = (y / ch) as usize;
    (col < size.columns() && line < size.screen_lines()).then_some((col, line))
}

/// Topmost image whose visible placement covers viewport cell `(col, line)`.
pub fn image_at(placements: &[VisibleImagePlacement], col: usize, line: usize) -> Option<u32> {
    // Placements are sorted by z-index then creation, so the last hit is drawn on top.
    placements
        .iter()
        .rev()
        .find(|p| {
            col >= p.col && col - p.col < p.cols && line >= p.line && line - p.line < p.rows
        })
        .map(|p| p.image_id)
}

/// Encode RGBA8 as a `CF_DIBV5` payload: `BITMAPV5HEADER` followed by bottom-up BGRA rows.
pub fn rgba_to_dibv5(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    const HEADER: usize = 124;
    let (w, h) = (width as usize, height as usize);
    let row = w.checked_mul(4)?;
    let size = row.checked_mul(h)?;
    if w == 0 || h == 0 || rgba.len() < size {
        return None;
    }

    let mut out = Vec::with_capacity(HEADER + size);
    let u32le = |out: &mut Vec<u8>, v: u32| out.extend_from_slice(&v.to_le_bytes());
    u32le(&mut out, HEADER as u32); // bV5Size
    out.extend_from_slice(&(width as i32).to_le_bytes()); // bV5Width
    out.extend_from_slice(&(height as i32).to_le_bytes()); // bV5Height (positive: bottom-up)
    out.extend_from_slice(&1u16.to_le_bytes()); // bV5Planes
    out.extend_from_slice(&32u16.to_le_bytes()); // bV5BitCount
    u32le(&mut out, 0); // bV5Compression = BI_RGB (BGRA, widest app support)
    u32le(&mut out, size as u32); // bV5SizeImage
    u32le(&mut out, 2835); // bV5XPelsPerMeter (72 DPI)
    u32le(&mut out, 2835); // bV5YPelsPerMeter
    u32le(&mut out, 0); // bV5ClrUsed
    u32le(&mut out, 0); // bV5ClrImportant
    u32le(&mut out, 0x00ff_0000); // bV5RedMask
    u32le(&mut out, 0x0000_ff00); // bV5GreenMask
    u32le(&mut out, 0x0000_00ff); // bV5BlueMask
    u32le(&mut out, 0xff00_0000); // bV5AlphaMask
    u32le(&mut out, 0x7352_4742); // bV5CSType = LCS_sRGB ('sRGB')
    out.extend_from_slice(&[0u8; 36]); // bV5Endpoints
    out.extend_from_slice(&[0u8; 12]); // bV5Gamma{Red,Green,Blue}
    u32le(&mut out, 4); // bV5Intent = LCS_GM_IMAGES
    u32le(&mut out, 0); // bV5ProfileData
    u32le(&mut out, 0); // bV5ProfileSize
    u32le(&mut out, 0); // bV5Reserved
    debug_assert_eq!(out.len(), HEADER);

    for y in (0..h).rev() {
        for px in rgba[y * row..(y + 1) * row].chunks_exact(4) {
            out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
    }
    Some(out)
}

/// Encode RGBA8 as PNG.
#[cfg(feature = "png")]
pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let size = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if width == 0 || height == 0 || rgba.len() < size {
        return None;
    }
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().ok()?;
        writer.write_image_data(&rgba[..size]).ok()?;
    }
    Some(out)
}

#[cfg(not(feature = "png"))]
pub fn encode_png(_width: u32, _height: u32, _rgba: &[u8]) -> Option<Vec<u8>> {
    None
}

/// Cache path for an exported image.
fn cache_path(img: &ImageCopy) -> PathBuf {
    std::env::temp_dir()
        .join("jcode-plus-media")
        .join(format!("image-{}-{}x{}.png", img.id, img.width, img.height))
}

/// Put `img` on the clipboard. Returns the cached PNG path when it could be written.
pub fn copy_to_clipboard(img: &ImageCopy) -> Result<Option<PathBuf>, String> {
    let dib = rgba_to_dibv5(img.width, img.height, &img.rgba)
        .ok_or_else(|| "image data is incomplete".to_string())?;
    let png = encode_png(img.width, img.height, &img.rgba);

    let path = png.as_ref().and_then(|png| {
        let path = cache_path(img);
        let dir = path.parent()?;
        std::fs::create_dir_all(dir).ok()?;
        std::fs::write(&path, png).ok()?;
        Some(path)
    });

    set_clipboard_image(&dib, png.as_deref())?;
    Ok(path)
}

#[cfg(windows)]
fn set_clipboard_image(dib: &[u8], png: Option<&[u8]>) -> Result<(), String> {
    use std::time::Duration;

    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
    };

    const CF_DIBV5: u32 = 17;

    // Another process may hold the clipboard briefly (clipboard managers, RDP).
    let mut opened = false;
    for _ in 0..20 {
        if unsafe { OpenClipboard(std::ptr::null_mut()) } != 0 {
            opened = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    if !opened {
        return Err("clipboard is busy".into());
    }

    let result = (|| {
        if unsafe { EmptyClipboard() } == 0 {
            return Err("could not clear the clipboard".to_string());
        }
        unsafe { put_clipboard(CF_DIBV5, dib)? };
        if let Some(png) = png {
            let name: Vec<u16> = "PNG\0".encode_utf16().collect();
            let format = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
            if format != 0 {
                // Optional: the bitmap alone is a usable clipboard image.
                let _ = unsafe { put_clipboard(format, png) };
            }
        }
        Ok(())
    })();

    unsafe { CloseClipboard() };
    result
}

/// Copy `data` into a movable global and hand it to the open clipboard.
#[cfg(windows)]
unsafe fn put_clipboard(format: u32, data: &[u8]) -> Result<(), String> {
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::DataExchange::SetClipboardData;
    use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};

    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, data.len());
        if handle.is_null() {
            return Err("out of memory".into());
        }
        let ptr = GlobalLock(handle);
        if ptr.is_null() {
            GlobalFree(handle);
            return Err("could not lock clipboard memory".into());
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr.cast::<u8>(), data.len());
        GlobalUnlock(handle);
        // On success the clipboard owns `handle`.
        if SetClipboardData(format, handle).is_null() {
            GlobalFree(handle);
            return Err("clipboard rejected the image".into());
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn set_clipboard_image(_dib: &[u8], _png: Option<&[u8]>) -> Result<(), String> {
    Err("image clipboard is only supported on Windows".into())
}

/// Write `img` as PNG to the media cache and return its path.
pub fn save_png(img: &ImageCopy) -> Result<PathBuf, String> {
    let png = encode_png(img.width, img.height, &img.rgba)
        .ok_or_else(|| "could not encode PNG".to_string())?;
    let path = cache_path(img);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    }
    std::fs::write(&path, png).map_err(|e| format!("could not write {}: {e}", path.display()))?;
    Ok(path)
}

/// Open `path` with the default OS handler (ShellExecuteW "open").
#[cfg(windows)]
pub fn open_with_os(path: &std::path::Path) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;

    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let verb: Vec<u16> = "open\0".encode_utf16().collect();
    let res = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            wide.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // Values <= 32 are errors (see ShellExecuteW docs).
    if res as isize > 32 { Ok(()) } else { Err(format!("no viewer could open it (code {})", res as isize)) }
}

#[cfg(not(windows))]
pub fn open_with_os(_path: &std::path::Path) -> Result<(), String> {
    Err("opening images is only supported on Windows".into())
}

/// Save as PNG and open in the OS viewer on a worker thread; reports the outcome as a toast.
pub fn spawn_open(img: ImageCopy, window_id: WindowId, proxy: EventLoopProxy<Event>) {
    let spawned = std::thread::Builder::new().name("open-media".into()).spawn(move || {
        let msg = match save_png(&img).and_then(|path| open_with_os(&path).map(|_| path)) {
            Ok(path) => format!("Opened image #{} ({})", img.id, path.display()),
            Err(err) => format!("Could not open image #{}: {err}", img.id),
        };
        log::info!("open-media: {msg}");
        let _ = proxy.send_event(Event::new(EventType::WorkspaceToast(Some(msg)), window_id));
    });
    if let Err(err) = spawned {
        log::warn!("open-media: could not start worker: {err}");
    }
}

/// Copy on a worker thread and report the outcome as a toast in `window_id`.
pub fn spawn_copy(img: ImageCopy, window_id: WindowId, proxy: EventLoopProxy<Event>) {
    let spawned = std::thread::Builder::new().name("copy-media".into()).spawn(move || {
        let msg = match copy_to_clipboard(&img) {
            Ok(Some(path)) => format!(
                "Copied image #{} ({}x{}) to the clipboard. Also saved {}",
                img.id,
                img.width,
                img.height,
                path.display()
            ),
            Ok(None) => {
                format!("Copied image #{} ({}x{}) to the clipboard", img.id, img.width, img.height)
            },
            Err(err) => format!("Could not copy image #{}: {err}", img.id),
        };
        log::info!("copy-media: {msg}");
        let _ = proxy.send_event(Event::new(EventType::WorkspaceToast(Some(msg)), window_id));
    });
    if let Err(err) = spawned {
        log::warn!("copy-media: could not start worker: {err}");
    }
}

impl Workspace {
    /// Image under the mouse, else the newest visible image of the focused terminal.
    pub fn image_for_copy(&mut self, window_size: &SizeInfo) -> Option<ImageCopy> {
        if let Some(img) = self.image_under_mouse(window_size) {
            return Some(img);
        }
        let tp = self.focused_or_any_terminal_pane_mut()?;
        let gfx = tp.terminal.lock().renderable_graphics();
        let newest = gfx.placements.last()?;
        gfx.images.iter().find(|i| i.id == newest.image_id).map(ImageCopy::from)
    }

    /// Ctrl+Click on an inline image: open it full size in the OS viewer. `true` when consumed
    /// (the release is swallowed too, so jcode never sees half a click).
    pub fn image_ctrl_click(
        &mut self,
        px: f32,
        py: f32,
        window_size: &SizeInfo,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) -> bool {
        let m = self.modifiers;
        if !m.control_key() || m.shift_key() || m.alt_key() {
            return false;
        }
        self.hover_pos = Some((px, py));
        let Some(img) = self.image_under_mouse(window_size) else { return false };
        spawn_open(img, window_id, proxy.clone());
        self.image_click_down = true;
        true
    }

    /// Image whose visible placement is under the mouse.
    pub fn image_under_mouse(&self, window_size: &SizeInfo) -> Option<ImageCopy> {
        let (cw, ch) = (window_size.cell_width(), window_size.cell_height());
        let (px, py) = self.hover_pos?;
        // Candidate panes with their content origin and terminal size.
        let mut candidates = Vec::new();
        if self.is_stock_single_terminal() {
            candidates.push((self.active_pane_id(), (0.0, 0.0), *window_size));
        } else {
            for &(id, outer) in &self.last_pane_rects {
                if outer.contains(px, py) {
                    let inner = self.pane_inner_rect(outer, ch);
                    candidates.push((id, (inner.x, inner.y), inner.to_size_info(cw, ch)));
                }
            }
        }
        for (id, origin, size) in candidates {
            let Some(PaneKind::Terminal(tp)) = self.panes.get(&id).map(|p| &p.kind) else {
                continue;
            };
            let Some((col, line)) = cell_at(px, py, origin, &size) else { continue };
            let gfx = tp.terminal.lock().renderable_graphics();
            if let Some(image_id) = image_at(&gfx.placements, col, line) {
                if let Some(frame) = gfx.images.iter().find(|i| i.id == image_id) {
                    return Some(frame.into());
                }
            }
        }
        None
    }

    /// Image `id` from any terminal pane (Images view rows), focused pane first.
    pub fn image_by_id(&self, id: u32) -> Option<ImageCopy> {
        let active = self.active_pane_id();
        let mut panes: Vec<_> = self.panes.iter().collect();
        panes.sort_by_key(|(pid, _)| **pid != active);
        panes.into_iter().find_map(|(_, pane)| match &pane.kind {
            PaneKind::Terminal(tp) => tp.terminal.lock().graphics().image(id).map(ImageCopy::from),
            PaneKind::Info(_) => None,
        })
    }

    /// `OpenImage` keybind: the selected row in the Images view, else the hovered (or newest)
    /// inline image, saved as PNG and opened in the OS viewer.
    pub fn open_image_action(
        &mut self,
        window_size: &SizeInfo,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) {
        let selected = match self.active_pane().map(|p| &p.kind) {
            Some(PaneKind::Info(info)) => info
                .selected_payload()
                .and_then(|p| p.strip_prefix("image:"))
                .and_then(|id| id.parse::<u32>().ok()),
            _ => None,
        };
        let img = match selected {
            Some(id) => self.image_by_id(id),
            None => self.image_for_copy(window_size),
        };
        match img {
            Some(img) => spawn_open(img, window_id, proxy.clone()),
            None => {
                let msg = "No inline image on screen to open".to_string();
                let _ = proxy.send_event(Event::new(EventType::WorkspaceToast(Some(msg)), window_id));
            },
        }
    }

    /// `CopyImage` keybind: copy the hovered (or newest) inline image.
    pub fn copy_image_action(
        &mut self,
        window_size: &SizeInfo,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) {
        match self.image_for_copy(window_size) {
            Some(img) => spawn_copy(img, window_id, proxy.clone()),
            None => {
                let msg = "No inline image on screen to copy".to_string();
                let _ = proxy.send_event(Event::new(EventType::WorkspaceToast(Some(msg)), window_id));
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn placement(id: u32, col: usize, line: usize, cols: usize, rows: usize) -> VisibleImagePlacement {
        VisibleImagePlacement {
            image_id: id,
            placement_id: 0,
            col,
            line,
            cols,
            rows,
            src_x: 0,
            src_y: 0,
            src_w: 0,
            src_h: 0,
            z_index: 0,
        }
    }

    #[test]
    fn image_at_hits_topmost_and_respects_edges() {
        let ps = [placement(1, 2, 1, 4, 3), placement(2, 4, 2, 2, 2)];
        assert_eq!(image_at(&ps, 2, 1), Some(1));
        assert_eq!(image_at(&ps, 5, 3), Some(2));
        assert_eq!(image_at(&ps, 4, 2), Some(2));
        assert_eq!(image_at(&ps, 6, 1), None);
        assert_eq!(image_at(&ps, 1, 1), None);
        assert_eq!(image_at(&ps, 2, 4), None);
        assert_eq!(image_at(&[placement(3, 0, 0, 0, 0)], 0, 0), None);
        assert_eq!(image_at(&[placement(3, usize::MAX - 1, 0, 5, 1)], usize::MAX, 0), Some(3));
    }

    #[test]
    fn cell_at_rejects_points_outside_the_grid() {
        // 10 cols x 5 lines of 8x16 with 2px padding.
        let size = SizeInfo::new(84.0, 84.0, 8.0, 16.0, 2.0, 2.0, false);
        let origin = (100.0, 50.0);
        assert_eq!(cell_at(102.0, 52.0, origin, &size), Some((0, 0)));
        assert_eq!(cell_at(102.0 + 8.0 * 9.5, 52.0 + 16.0 * 4.5, origin, &size), Some((9, 4)));
        assert_eq!(cell_at(101.0, 60.0, origin, &size), None);
        assert_eq!(cell_at(102.0 + 80.0, 60.0, origin, &size), None);
        assert_eq!(cell_at(110.0, 52.0 + 80.0, origin, &size), None);
        assert_eq!(cell_at(-5000.0, -5000.0, origin, &size), None);
        assert_eq!(cell_at(f32::NAN, 60.0, origin, &size), None);
    }

    #[test]
    fn dibv5_is_bottom_up_bgra() {
        // 2x2: red, green / blue, half-transparent white.
        let rgba = [255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128];
        let dib = rgba_to_dibv5(2, 2, &rgba).unwrap();
        assert_eq!(dib.len(), 124 + 16);
        assert_eq!(u32::from_le_bytes(dib[0..4].try_into().unwrap()), 124);
        assert_eq!(i32::from_le_bytes(dib[4..8].try_into().unwrap()), 2);
        assert_eq!(i32::from_le_bytes(dib[8..12].try_into().unwrap()), 2);
        assert_eq!(u16::from_le_bytes(dib[14..16].try_into().unwrap()), 32);
        assert_eq!(u32::from_le_bytes(dib[52..56].try_into().unwrap()), 0xff00_0000);
        // First stored row is the bottom row.
        assert_eq!(&dib[124..132], &[255, 0, 0, 255, 255, 255, 255, 128]);
        assert_eq!(&dib[132..140], &[0, 0, 255, 255, 0, 255, 0, 255]);
        assert!(rgba_to_dibv5(2, 2, &rgba[..15]).is_none());
        assert!(rgba_to_dibv5(0, 2, &rgba).is_none());
    }

    #[cfg(feature = "png")]
    #[test]
    fn save_png_writes_cache_file() {
        let img = ImageCopy { id: 900_001, width: 1, height: 1, rgba: Arc::new(vec![1, 2, 3, 4]) };
        let path = save_png(&img).unwrap();
        assert!(path.ends_with("image-900001-1x1.png"));
        assert!(std::fs::metadata(&path).unwrap().len() > 8);
        let _ = std::fs::remove_file(path);
    }

    #[cfg(feature = "png")]
    #[test]
    fn png_roundtrip() {
        let rgba: Vec<u8> = (0..3 * 2 * 4).map(|i| (i * 10) as u8).collect();
        let bytes = encode_png(3, 2, &rgba).unwrap();
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (3, 2));
        assert_eq!(&buf[..info.buffer_size()], &rgba[..]);
    }
}
