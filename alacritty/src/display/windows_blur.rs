//! Real "glass" on Windows: blur the desktop behind transparent window pixels.
//!
//! winit's `set_blur` does nothing on Windows, so glossy themes (Aero) call
//! `SetWindowCompositionAttribute` with `ACCENT_ENABLE_BLURBEHIND`, the same mechanism the
//! Windows shell uses for its translucent surfaces. It is resolved at runtime from user32 so a
//! missing export (very old or unusual systems) simply leaves the window unblurred. The call
//! is made only when the blur setting changes, never per frame.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::{BOOL, HWND};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

#[repr(C)]
struct WindowCompositionAttribData {
    attrib: u32,
    pv_data: *mut c_void,
    cb_data: usize,
}

type SetWindowCompositionAttribute =
    unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> BOOL;

const WCA_ACCENT_POLICY: u32 = 19;
const ACCENT_DISABLED: u32 = 0;
const ACCENT_ENABLE_BLURBEHIND: u32 = 3;

fn swca() -> Option<SetWindowCompositionAttribute> {
    static FN: OnceLock<Option<usize>> = OnceLock::new();
    let addr = *FN.get_or_init(|| unsafe {
        let user32 = LoadLibraryA(c"user32.dll".as_ptr().cast());
        if user32.is_null() {
            return None;
        }
        GetProcAddress(user32, c"SetWindowCompositionAttribute".as_ptr().cast()).map(|f| f as usize)
    });
    // SAFETY: the address was resolved from user32 for this exact exported signature.
    addr.map(|a| unsafe { std::mem::transmute::<usize, SetWindowCompositionAttribute>(a) })
}

/// Enable or disable the blur-behind accent for `hwnd` (raw `isize` HWND from winit).
pub fn set_blur_behind(hwnd: isize, enable: bool) {
    let Some(set) = swca() else {
        log::debug!("SetWindowCompositionAttribute unavailable, window blur disabled");
        return;
    };
    let mut policy = AccentPolicy {
        accent_state: if enable { ACCENT_ENABLE_BLURBEHIND } else { ACCENT_DISABLED },
        accent_flags: 0,
        gradient_color: 0,
        animation_id: 0,
    };
    let mut data = WindowCompositionAttribData {
        attrib: WCA_ACCENT_POLICY,
        pv_data: (&mut policy as *mut AccentPolicy).cast(),
        cb_data: std::mem::size_of::<AccentPolicy>(),
    };
    // SAFETY: valid window handle from winit and correctly sized attribute data.
    let ok = unsafe { set(hwnd as HWND, &mut data) };
    if ok == 0 {
        log::debug!("SetWindowCompositionAttribute(blur={enable}) failed");
    }
}
