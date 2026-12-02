//! Harness composer attachments: the "+ Files" picker (native multi-select dialog) and
//! clipboard images / copied files for Ctrl+V.
//!
//! Attachments are plain file paths. On submit each one is sent to jcode as its own
//! bracketed paste, which is exactly how a file dropped on jcode's terminal arrives:
//! jcode attaches image files as `[image N]` and inserts other paths as text. A pasted
//! clipboard bitmap is first written to a temp PNG so it takes the same path.
//!
//! Dialogs and PNG encoding run on worker threads; results are queued here per pane and
//! the window is woken, the harness drains them on its next frame.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use alacritty_terminal::event::Event as TerminalEvent;

use crate::event::{EventProxy, EventType};
use crate::workspace::layout::PaneId;

/// Most attachments kept per composer.
pub const MAX_ATTACH: usize = 12;

/// Finished picks / pastes waiting for the UI thread: (pane, paths, error notice).
static READY: Mutex<Vec<(PaneId, Vec<PathBuf>, Option<String>)>> = Mutex::new(Vec::new());

fn deliver(pane: PaneId, paths: Vec<PathBuf>, err: Option<String>, wake: &EventProxy) {
    if let Ok(mut q) = READY.lock() {
        q.push((pane, paths, err));
    }
    wake.send_event(EventType::Terminal(TerminalEvent::Wakeup));
}

/// Take everything delivered for any pane.
pub fn drain() -> Vec<(PaneId, Vec<PathBuf>, Option<String>)> {
    READY.lock().map(|mut q| std::mem::take(&mut *q)).unwrap_or_default()
}

/// True for extensions jcode attaches as images when a path is pasted.
pub fn is_image(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        matches!(e.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "ico" | "tif" | "tiff")
    })
}

/// Chip label: file name only.
pub fn chip_name(path: &Path) -> String {
    path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
}

/// Open the native multi-select file dialog without blocking the UI thread.
pub fn pick_files(pane: PaneId, start: Option<PathBuf>, wake: EventProxy) {
    #[cfg(windows)]
    let owner = win::foreground_own_window();
    let spawned = std::thread::Builder::new().name("jcode-harness-files".into()).spawn(move || {
        #[cfg(windows)]
        let picked = win::pick_many("Attach files to jcode", start.as_deref(), owner);
        #[cfg(not(windows))]
        let picked: Vec<PathBuf> = {
            let _ = start;
            Vec::new()
        };
        if !picked.is_empty() {
            deliver(pane, picked, None, &wake);
        }
    });
    let _ = spawned;
}

/// What a Ctrl+V in the composer should do.
pub enum Clip {
    /// Plain text: insert it.
    Text(String),
    /// Handled asynchronously (image being saved) or synchronously (copied files queued).
    Attaching,
    Nothing,
}

/// Read the clipboard for a composer paste. Text wins when present (spreadsheets and some
/// browsers put text and a bitmap together); otherwise copied files are attached, and a
/// bitmap is saved to a temp PNG on a worker thread and attached.
pub fn paste(pane: PaneId, wake: &EventProxy) -> Clip {
    if let Some(t) = crate::workspace::theme_custom::clipboard_text().filter(|t| !t.is_empty()) {
        return Clip::Text(t);
    }
    #[cfg(windows)]
    {
        let files = win::clipboard_files();
        if !files.is_empty() {
            deliver(pane, files, None, wake);
            return Clip::Attaching;
        }
        if let Some(img) = win::clipboard_image() {
            let wake = wake.clone();
            let _ = std::thread::Builder::new().name("jcode-harness-paste".into()).spawn(move || {
                match save_clip_image(img) {
                    Ok(p) => deliver(pane, vec![p], None, &wake),
                    Err(e) => deliver(pane, Vec::new(), Some(e), &wake),
                }
            });
            return Clip::Attaching;
        }
    }
    let _ = (pane, wake);
    Clip::Nothing
}

/// Clipboard image as read: PNG bytes as-is, or a decoded bitmap.
pub enum ClipImage {
    Png(Vec<u8>),
    Rgba { width: u32, height: u32, rgba: Vec<u8> },
}

fn media_dir() -> PathBuf {
    std::env::temp_dir().join("jcode-plus-media")
}

fn save_clip_image(img: ClipImage) -> Result<PathBuf, String> {
    let png = match img {
        ClipImage::Png(b) => b,
        ClipImage::Rgba { width, height, rgba } => crate::workspace::copy_media::encode_png(width, height, &rgba)
            .ok_or_else(|| "could not encode the pasted image".to_string())?,
    };
    let dir = media_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis());
    let path = dir.join(format!("paste-{ms}.png"));
    std::fs::write(&path, png).map_err(|e| e.to_string())?;
    Ok(path)
}

/// Decode a packed DIB (`BITMAPINFOHEADER` or V4/V5 header + pixels), 24 or 32 bpp,
/// into top-down RGBA. 32 bpp bitmaps with an all-zero alpha channel are made opaque.
pub fn dib_to_rgba(dib: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let u32_at = |o: usize| dib.get(o..o + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    let u16_at = |o: usize| dib.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let hsize = u32_at(0)? as usize;
    if hsize < 40 {
        return None;
    }
    let width = u32_at(4)? as i32;
    let height = u32_at(8)? as i32;
    let bpp = u16_at(14)?;
    let compression = u32_at(16)?;
    let clr_used = u32_at(32)? as usize;
    if width <= 0 || height == 0 || !matches!(bpp, 24 | 32) || !matches!(compression, 0 | 3) {
        return None;
    }
    let (w, h) = (width as usize, height.unsigned_abs() as usize);
    if w > 32768 || h > 32768 {
        return None;
    }
    let masks = if compression == 3 && hsize == 40 { 12 } else { 0 };
    let off = hsize + masks + clr_used * 4;
    let stride = (w * bpp as usize).div_ceil(32) * 4;
    if dib.len() < off + stride * h {
        return None;
    }
    let px = bpp as usize / 8;
    let mut out = vec![0u8; w * h * 4];
    let mut any_alpha = false;
    for y in 0..h {
        let src_row = if height > 0 { h - 1 - y } else { y };
        let row = &dib[off + src_row * stride..];
        for x in 0..w {
            let s = &row[x * px..x * px + px];
            let d = &mut out[(y * w + x) * 4..(y * w + x) * 4 + 4];
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = if px == 4 { s[3] } else { 255 };
            any_alpha |= px == 4 && s[3] != 0;
        }
    }
    if px == 4 && !any_alpha {
        for a in out.iter_mut().skip(3).step_by(4) {
            *a = 255;
        }
    }
    Some((w as u32, h as u32, out))
}

#[cfg(windows)]
mod win {
    //! Clipboard reads and a multi-select `IFileOpenDialog` over raw windows-sys COM.

    use std::ffi::c_void;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};
    use std::ptr::null_mut;

    use windows_sys::Win32::Foundation::HWND;
    use windows_sys::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    };
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
    use windows_sys::Win32::UI::Shell::{
        DragQueryFileW, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FileOpenDialog,
        SHCreateItemFromParsingName, SIGDN_FILESYSPATH,
    };
    use windows_sys::core::{GUID, HRESULT, PCWSTR, PWSTR};

    use super::ClipImage;

    const CF_DIB: u32 = 8;
    const CF_HDROP: u32 = 15;
    const CF_DIBV5: u32 = 17;

    const IID_IFILEOPENDIALOG: GUID = GUID::from_u128(0xd57c7288_d4ad_4768_be02_9d969532d960);
    const IID_ISHELLITEM: GUID = GUID::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);

    type Fp = usize;

    #[repr(C)]
    struct IUnknownVtbl {
        _query_interface: Fp,
        _add_ref: Fp,
        release: unsafe extern "system" fn(*mut c_void) -> u32,
    }

    /// `IFileOpenDialog` vtable (IModalWindow, IFileDialog, then GetResults).
    #[repr(C)]
    struct OpenDialogVtbl {
        base: IUnknownVtbl,
        show: unsafe extern "system" fn(*mut c_void, HWND) -> HRESULT,
        _set_file_types: Fp,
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
        _set_file_name: Fp,
        _get_file_name: Fp,
        set_title: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
        set_ok_button_label: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HRESULT,
        _set_file_name_label: Fp,
        _get_result: Fp,
        _add_place: Fp,
        _set_default_extension: Fp,
        _close: Fp,
        _set_client_guid: Fp,
        _clear_client_data: Fp,
        _set_filter: Fp,
        get_results: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
    }

    #[repr(C)]
    struct ShellItemArrayVtbl {
        base: IUnknownVtbl,
        _bind_to_handler: Fp,
        _get_property_store: Fp,
        _get_property_description_list: Fp,
        _get_attributes: Fp,
        get_count: unsafe extern "system" fn(*mut c_void, *mut u32) -> HRESULT,
        get_item_at: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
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

    /// Foreground HWND if it belongs to this process (dialog owner).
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

    pub fn pick_many(title: &str, start: Option<&Path>, owner: isize) -> Vec<PathBuf> {
        unsafe {
            let hr = CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
            let out = pick_inner(title, start, owner);
            if hr >= 0 {
                CoUninitialize();
            }
            out
        }
    }

    unsafe fn pick_inner(title: &str, start: Option<&Path>, owner: isize) -> Vec<PathBuf> {
        let mut out = Vec::new();
        unsafe {
            let mut dialog: *mut c_void = null_mut();
            let hr = CoCreateInstance(&FileOpenDialog, null_mut(), CLSCTX_INPROC_SERVER, &IID_IFILEOPENDIALOG, &mut dialog);
            if hr < 0 || dialog.is_null() {
                return out;
            }
            let fd = vtbl::<OpenDialogVtbl>(dialog);
            let mut opts = 0u32;
            (fd.get_options)(dialog, &mut opts);
            (fd.set_options)(
                dialog,
                opts | FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_FILEMUSTEXIST,
            );
            let title_w = wide(std::ffi::OsStr::new(title));
            (fd.set_title)(dialog, title_w.as_ptr());
            let ok_w = wide(std::ffi::OsStr::new("Attach"));
            (fd.set_ok_button_label)(dialog, ok_w.as_ptr());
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
            if (fd.show)(dialog, owner as HWND) >= 0 {
                let mut arr: *mut c_void = null_mut();
                if (fd.get_results)(dialog, &mut arr) >= 0 && !arr.is_null() {
                    let av = vtbl::<ShellItemArrayVtbl>(arr);
                    let mut n = 0u32;
                    (av.get_count)(arr, &mut n);
                    for i in 0..n.min(64) {
                        let mut item: *mut c_void = null_mut();
                        if (av.get_item_at)(arr, i, &mut item) < 0 || item.is_null() {
                            continue;
                        }
                        let si = vtbl::<ShellItemVtbl>(item);
                        let mut name: PWSTR = null_mut();
                        if (si.get_display_name)(item, SIGDN_FILESYSPATH, &mut name) >= 0 && !name.is_null() {
                            let mut len = 0usize;
                            while *name.add(len) != 0 {
                                len += 1;
                            }
                            let slice = std::slice::from_raw_parts(name, len);
                            out.push(PathBuf::from(std::ffi::OsString::from_wide(slice)));
                            CoTaskMemFree(name as *const c_void);
                        }
                        release(item);
                    }
                    release(arr);
                }
            }
            release(dialog);
        }
        out
    }

    /// Run `f` with the clipboard open (retrying briefly while another process holds it).
    fn with_clipboard<T>(f: impl FnOnce() -> Option<T>) -> Option<T> {
        let mut opened = false;
        for _ in 0..10 {
            if unsafe { OpenClipboard(null_mut()) } != 0 {
                opened = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(15));
        }
        if !opened {
            return None;
        }
        let out = f();
        unsafe { CloseClipboard() };
        out
    }

    /// Bytes of clipboard format `fmt` (clipboard must be open).
    fn global_bytes(fmt: u32) -> Option<Vec<u8>> {
        unsafe {
            if IsClipboardFormatAvailable(fmt) == 0 {
                return None;
            }
            let h = GetClipboardData(fmt);
            if h.is_null() {
                return None;
            }
            let size = GlobalSize(h);
            let p = GlobalLock(h);
            if p.is_null() || size == 0 {
                return None;
            }
            let v = std::slice::from_raw_parts(p as *const u8, size).to_vec();
            GlobalUnlock(h);
            Some(v)
        }
    }

    /// Files copied in Explorer (CF_HDROP).
    pub fn clipboard_files() -> Vec<PathBuf> {
        with_clipboard(|| unsafe {
            if IsClipboardFormatAvailable(CF_HDROP) == 0 {
                return None;
            }
            let h = GetClipboardData(CF_HDROP);
            if h.is_null() {
                return None;
            }
            let n = DragQueryFileW(h, u32::MAX, null_mut(), 0);
            let mut out = Vec::new();
            for i in 0..n.min(64) {
                let len = DragQueryFileW(h, i, null_mut(), 0) as usize;
                let mut buf = vec![0u16; len + 1];
                let got = DragQueryFileW(h, i, buf.as_mut_ptr(), buf.len() as u32) as usize;
                let p = PathBuf::from(std::ffi::OsString::from_wide(&buf[..got.min(len)]));
                if p.is_file() {
                    out.push(p);
                }
            }
            Some(out)
        })
        .unwrap_or_default()
    }

    /// Clipboard bitmap: the registered "PNG" format when offered, else CF_DIBV5 / CF_DIB.
    pub fn clipboard_image() -> Option<ClipImage> {
        with_clipboard(|| {
            let name: Vec<u16> = "PNG\0".encode_utf16().collect();
            let png_fmt = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
            if png_fmt != 0 {
                if let Some(b) = global_bytes(png_fmt).filter(|b| b.starts_with(b"\x89PNG")) {
                    return Some(ClipImage::Png(b));
                }
            }
            for fmt in [CF_DIBV5, CF_DIB] {
                if let Some((width, height, rgba)) = global_bytes(fmt).and_then(|d| super::dib_to_rgba(&d)) {
                    return Some(ClipImage::Rgba { width, height, rgba });
                }
            }
            None
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dib(w: i32, h: i32, bpp: u16, px: &[u8]) -> Vec<u8> {
        let mut d = Vec::new();
        d.extend_from_slice(&40u32.to_le_bytes());
        d.extend_from_slice(&w.to_le_bytes());
        d.extend_from_slice(&h.to_le_bytes());
        d.extend_from_slice(&1u16.to_le_bytes());
        d.extend_from_slice(&bpp.to_le_bytes());
        d.extend_from_slice(&[0; 24]);
        d.extend_from_slice(px);
        d
    }

    #[test]
    fn dib_bottom_up_24bpp_is_flipped_and_opaque() {
        // 1x2, rows padded to 4 bytes; bottom row first (blue), then top (red).
        let px = [255, 0, 0, 0, 0, 0, 255, 0];
        let (w, h, rgba) = dib_to_rgba(&dib(1, 2, 24, &px)).unwrap();
        assert_eq!((w, h), (1, 2));
        assert_eq!(rgba, vec![255, 0, 0, 255, 0, 0, 255, 255]);
    }

    #[test]
    fn dib_32bpp_zero_alpha_becomes_opaque_and_rejects_short() {
        let px = [1, 2, 3, 0];
        let (_, _, rgba) = dib_to_rgba(&dib(1, 1, 32, &px)).unwrap();
        assert_eq!(rgba, vec![3, 2, 1, 255]);
        assert!(dib_to_rgba(&dib(2, 2, 32, &px)).is_none());
        assert!(dib_to_rgba(&dib(1, 1, 8, &px)).is_none());
    }

    #[test]
    fn image_extensions() {
        assert!(is_image(Path::new("a/b.PNG")));
        assert!(!is_image(Path::new("main.rs")));
        assert_eq!(chip_name(Path::new("C:/x/shot.png")), "shot.png");
    }
}
