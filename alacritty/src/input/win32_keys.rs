//! ConPTY win32-input-mode key encoding (`CSI ? 9001 h`, spec IMP-005 / CON-005).
//!
//! jcode runs behind ConPTY on Windows. ConPTY cannot forward the kitty keyboard protocol
//! (CSI u) to console apps, so Ctrl+M / Ctrl+I / Ctrl+[ / Shift+Enter / Ctrl+Enter would collapse
//! into CR, Tab and Esc. OpenConsole instead asks the terminal for win32-input-mode, in which
//! every key press and release is sent as a serialized `KEY_EVENT_RECORD`:
//!
//! `ESC [ Vk ; Sc ; Uc ; Kd ; Cs ; Rc _`
//!
//! ConPTY turns these back into native console key events, so crossterm (jcode) sees the real
//! virtual key plus modifier state and every chord is unambiguous.

use winit::event::{ElementState, KeyEvent};
use winit::keyboard::{Key, KeyCode, KeyLocation, ModifiersState, NamedKey, PhysicalKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;

// `dwControlKeyState` bits.
pub const RIGHT_ALT_PRESSED: u32 = 0x0001;
pub const LEFT_ALT_PRESSED: u32 = 0x0002;
pub const RIGHT_CTRL_PRESSED: u32 = 0x0004;
pub const LEFT_CTRL_PRESSED: u32 = 0x0008;
pub const SHIFT_PRESSED: u32 = 0x0010;
pub const ENHANCED_KEY: u32 = 0x0100;

/// One serialized console key event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Win32Key {
    pub vk: u16,
    pub scan: u16,
    pub unicode: u16,
    pub down: bool,
    pub control: u32,
    pub repeat: u16,
}

impl Win32Key {
    /// Press + release of an unmodified key (synthesized keys such as Stop's Esc).
    pub fn tap(vk: u16, scan: u16, unicode: u16) -> Vec<u8> {
        let down = Win32Key { vk, scan, unicode, down: true, control: 0, repeat: 1 };
        let mut out = down.encode();
        out.extend(Win32Key { down: false, ..down }.encode());
        out
    }

    pub fn encode(&self) -> Vec<u8> {
        format!(
            "\x1b[{};{};{};{};{};{}_",
            self.vk,
            self.scan,
            self.unicode,
            u8::from(self.down),
            self.control,
            self.repeat.max(1)
        )
        .into_bytes()
    }
}

/// Modifier state as `dwControlKeyState` (left variants; the side is not tracked per key).
pub fn control_state(mods: ModifiersState, enhanced: bool) -> u32 {
    let mut cs = 0;
    if mods.shift_key() {
        cs |= SHIFT_PRESSED;
    }
    if mods.control_key() {
        cs |= LEFT_CTRL_PRESSED;
    }
    if mods.alt_key() {
        cs |= LEFT_ALT_PRESSED;
    }
    if enhanced {
        cs |= ENHANCED_KEY;
    }
    cs
}

/// Keyboard-layout independent virtual key for a physical key (US positions). Used when the OS
/// cannot map the scan code (and in tests).
pub fn vk_for_code(code: KeyCode) -> Option<u16> {
    use KeyCode as K;
    let vk = match code {
        K::KeyA => 0x41,
        K::KeyB => 0x42,
        K::KeyC => 0x43,
        K::KeyD => 0x44,
        K::KeyE => 0x45,
        K::KeyF => 0x46,
        K::KeyG => 0x47,
        K::KeyH => 0x48,
        K::KeyI => 0x49,
        K::KeyJ => 0x4A,
        K::KeyK => 0x4B,
        K::KeyL => 0x4C,
        K::KeyM => 0x4D,
        K::KeyN => 0x4E,
        K::KeyO => 0x4F,
        K::KeyP => 0x50,
        K::KeyQ => 0x51,
        K::KeyR => 0x52,
        K::KeyS => 0x53,
        K::KeyT => 0x54,
        K::KeyU => 0x55,
        K::KeyV => 0x56,
        K::KeyW => 0x57,
        K::KeyX => 0x58,
        K::KeyY => 0x59,
        K::KeyZ => 0x5A,
        K::Digit0 => 0x30,
        K::Digit1 => 0x31,
        K::Digit2 => 0x32,
        K::Digit3 => 0x33,
        K::Digit4 => 0x34,
        K::Digit5 => 0x35,
        K::Digit6 => 0x36,
        K::Digit7 => 0x37,
        K::Digit8 => 0x38,
        K::Digit9 => 0x39,
        K::Backspace => 0x08,
        K::Tab => 0x09,
        K::Enter | K::NumpadEnter => 0x0D,
        K::ShiftLeft | K::ShiftRight => 0x10,
        K::ControlLeft | K::ControlRight => 0x11,
        K::AltLeft | K::AltRight => 0x12,
        K::Pause => 0x13,
        K::CapsLock => 0x14,
        K::Escape => 0x1B,
        K::Space => 0x20,
        K::PageUp => 0x21,
        K::PageDown => 0x22,
        K::End => 0x23,
        K::Home => 0x24,
        K::ArrowLeft => 0x25,
        K::ArrowUp => 0x26,
        K::ArrowRight => 0x27,
        K::ArrowDown => 0x28,
        K::Insert => 0x2D,
        K::Delete => 0x2E,
        K::SuperLeft => 0x5B,
        K::SuperRight => 0x5C,
        K::ContextMenu => 0x5D,
        K::Numpad0 => 0x60,
        K::Numpad1 => 0x61,
        K::Numpad2 => 0x62,
        K::Numpad3 => 0x63,
        K::Numpad4 => 0x64,
        K::Numpad5 => 0x65,
        K::Numpad6 => 0x66,
        K::Numpad7 => 0x67,
        K::Numpad8 => 0x68,
        K::Numpad9 => 0x69,
        K::NumpadMultiply => 0x6A,
        K::NumpadAdd => 0x6B,
        K::NumpadSubtract => 0x6D,
        K::NumpadDecimal => 0x6E,
        K::NumpadDivide => 0x6F,
        K::F1 => 0x70,
        K::F2 => 0x71,
        K::F3 => 0x72,
        K::F4 => 0x73,
        K::F5 => 0x74,
        K::F6 => 0x75,
        K::F7 => 0x76,
        K::F8 => 0x77,
        K::F9 => 0x78,
        K::F10 => 0x79,
        K::F11 => 0x7A,
        K::F12 => 0x7B,
        K::NumLock => 0x90,
        K::ScrollLock => 0x91,
        K::Semicolon => 0xBA,
        K::Equal => 0xBB,
        K::Comma => 0xBC,
        K::Minus => 0xBD,
        K::Period => 0xBE,
        K::Slash => 0xBF,
        K::Backquote => 0xC0,
        K::BracketLeft => 0xDB,
        K::Backslash => 0xDC,
        K::BracketRight => 0xDD,
        K::Quote => 0xDE,
        K::IntlBackslash => 0xE2,
        _ => return None,
    };
    Some(vk)
}

/// Virtual key for a logical named key (fallback when the physical key is unidentified).
fn vk_for_named(named: NamedKey, location: KeyLocation) -> Option<u16> {
    let code = match named {
        NamedKey::Enter if location == KeyLocation::Numpad => KeyCode::NumpadEnter,
        NamedKey::Enter => KeyCode::Enter,
        NamedKey::Tab => KeyCode::Tab,
        NamedKey::Escape => KeyCode::Escape,
        NamedKey::Backspace => KeyCode::Backspace,
        NamedKey::Space => KeyCode::Space,
        NamedKey::ArrowLeft => KeyCode::ArrowLeft,
        NamedKey::ArrowRight => KeyCode::ArrowRight,
        NamedKey::ArrowUp => KeyCode::ArrowUp,
        NamedKey::ArrowDown => KeyCode::ArrowDown,
        NamedKey::Home => KeyCode::Home,
        NamedKey::End => KeyCode::End,
        NamedKey::PageUp => KeyCode::PageUp,
        NamedKey::PageDown => KeyCode::PageDown,
        NamedKey::Insert => KeyCode::Insert,
        NamedKey::Delete => KeyCode::Delete,
        NamedKey::Shift => KeyCode::ShiftLeft,
        NamedKey::Control => KeyCode::ControlLeft,
        NamedKey::Alt => KeyCode::AltLeft,
        _ => return None,
    };
    vk_for_code(code)
}

/// Keys whose console records carry `ENHANCED_KEY` (the grey navigation block, right Ctrl/Alt,
/// numpad Enter and divide).
fn is_enhanced(code: KeyCode) -> bool {
    use KeyCode as K;
    matches!(
        code,
        K::ArrowLeft
            | K::ArrowRight
            | K::ArrowUp
            | K::ArrowDown
            | K::Home
            | K::End
            | K::PageUp
            | K::PageDown
            | K::Insert
            | K::Delete
            | K::NumpadEnter
            | K::NumpadDivide
            | K::ControlRight
            | K::AltRight
    )
}

/// Set-1 scan code for the physical key (0 off Windows, which consoles accept).
fn scan_code(physical: PhysicalKey) -> u16 {
    #[cfg(windows)]
    {
        use winit::platform::scancode::PhysicalKeyExtScancode;
        // Extended keys come back as 0xE0xx; the record wants the low byte plus ENHANCED_KEY.
        physical.to_scancode().map_or(0, |s| (s & 0xFF) as u16)
    }
    #[cfg(not(windows))]
    {
        let _ = physical;
        0
    }
}

/// Map a scan code to the layout-aware virtual key with the OS keymap.
#[cfg(windows)]
fn os_vk(physical: PhysicalKey) -> Option<u16> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VSC_TO_VK_EX, MapVirtualKeyW};
    use winit::platform::scancode::PhysicalKeyExtScancode;
    let scan = physical.to_scancode()?;
    // MapVirtualKeyW expects extended scan codes as 0xE0xx.
    let vk = unsafe { MapVirtualKeyW(scan, MAPVK_VSC_TO_VK_EX) };
    // Collapse left/right modifier VKs to the generic ones console apps expect.
    match vk {
        0 => None,
        0xA0 | 0xA1 => Some(0x10),
        0xA2 | 0xA3 => Some(0x11),
        0xA4 | 0xA5 => Some(0x12),
        vk => Some(vk as u16),
    }
}

#[cfg(not(windows))]
fn os_vk(_physical: PhysicalKey) -> Option<u16> {
    None
}

/// The UTF-16 unit the console would report for this key with all modifiers applied (control
/// characters included, e.g. 0x0D for Ctrl+M and Shift+Enter, 0x1B for Ctrl+[).
fn unicode_unit(key: &KeyEvent, mods: ModifiersState) -> u16 {
    let text = key.text_with_all_modifiers().unwrap_or_default();
    let mut units = text.encode_utf16();
    if let (Some(unit), None) = (units.next(), units.next()) {
        return unit;
    }
    // Releases and some Ctrl chords carry no text: derive what the console produces.
    match key.logical_key.as_ref() {
        Key::Named(NamedKey::Enter) => 0x0D,
        Key::Named(NamedKey::Tab) => 0x09,
        Key::Named(NamedKey::Escape) => 0x1B,
        Key::Named(NamedKey::Backspace) => 0x08,
        Key::Named(NamedKey::Space) => 0x20,
        Key::Character(s) => {
            let c = key.key_without_modifiers();
            let base = match c.as_ref() {
                Key::Character(b) => b.chars().next(),
                _ => s.chars().next(),
            };
            match base {
                Some(c) if mods.control_key() && !mods.alt_key() => ctrl_unit(c).unwrap_or(0),
                Some(c) if c.len_utf16() == 1 => {
                    let mut buf = [0u16; 1];
                    c.encode_utf16(&mut buf)[0]
                },
                _ => 0,
            }
        },
        _ => 0,
    }
}

/// C0 code for Ctrl+<char>, like the console (`Ctrl+M` = CR, `Ctrl+[` = ESC).
fn ctrl_unit(c: char) -> Option<u16> {
    let c = c.to_ascii_uppercase();
    match c {
        '@'..='_' => Some(c as u16 - 0x40),
        '2' | ' ' => Some(0),
        _ => None,
    }
}

/// Build the console key record for a winit key event, or `None` when the key has no virtual
/// key (e.g. dead keys, unidentified media keys).
pub fn key_record(key: &KeyEvent, mods: ModifiersState) -> Option<Win32Key> {
    let code = match key.physical_key {
        PhysicalKey::Code(code) => Some(code),
        PhysicalKey::Unidentified(_) => None,
    };
    // Text keys follow the active layout (AZERTY `A` is on the US `Q` position); named keys use
    // the fixed table so numpad / navigation keys keep their real virtual key.
    let layout_vk = || os_vk(key.physical_key);
    let fixed_vk = || code.and_then(vk_for_code);
    let vk = match key.logical_key {
        Key::Character(_) => layout_vk().or_else(fixed_vk),
        _ => fixed_vk().or_else(layout_vk),
    }
    .or_else(|| match key.logical_key {
        Key::Named(named) => vk_for_named(named, key.location),
        _ => None,
    })?;
    let enhanced = code.is_some_and(is_enhanced);
    Some(Win32Key {
        vk,
        scan: scan_code(key.physical_key),
        unicode: unicode_unit(key, mods),
        down: key.state == ElementState::Pressed,
        control: control_state(mods, enhanced),
        repeat: 1,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(vk: u16, unicode: u16, down: bool, control: u32) -> Vec<u8> {
        Win32Key { vk, scan: 0, unicode, down, control, repeat: 1 }.encode()
    }

    #[test]
    fn record_format() {
        let r = Win32Key { vk: 0x0D, scan: 0x1C, unicode: 13, down: true, control: 0x10, repeat: 1 };
        assert_eq!(r.encode(), b"\x1b[13;28;13;1;16;1_".to_vec());
        let up = Win32Key { down: false, repeat: 0, ..r };
        assert_eq!(up.encode(), b"\x1b[13;28;13;0;16;1_".to_vec(), "repeat is at least 1");
        assert_eq!(Win32Key::tap(0x1B, 1, 0x1B), b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_".to_vec());
        // Must match the static Stop / Enter taps in workspace::stop_queue.
        let mode = alacritty_terminal::term::TermMode::WIN32_INPUT;
        assert_eq!(crate::workspace::stop_queue::stop_bytes(mode), Win32Key::tap(0x1B, 1, 0x1B));
        assert_eq!(crate::workspace::stop_queue::enter_bytes(mode), Win32Key::tap(0x0D, 0x1C, 0x0D));
    }

    #[test]
    fn ambiguous_chords_stay_distinct() {
        let shift = control_state(ModifiersState::SHIFT, false);
        let ctrl = control_state(ModifiersState::CONTROL, false);
        // Enter, Shift+Enter, Ctrl+Enter and Ctrl+M all carry CR but differ in VK or state.
        let enter = rec(vk_for_code(KeyCode::Enter).unwrap(), 13, true, 0);
        let shift_enter = rec(0x0D, 13, true, shift);
        let ctrl_enter = rec(0x0D, 10, true, ctrl);
        let ctrl_m = rec(vk_for_code(KeyCode::KeyM).unwrap(), ctrl_unit('m').unwrap(), true, ctrl);
        let all = [&enter, &shift_enter, &ctrl_enter, &ctrl_m];
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
        assert_eq!(ctrl_m, b"\x1b[77;0;13;1;8;1_".to_vec());
        // Ctrl+I vs Tab, Ctrl+[ vs Esc.
        assert_eq!(ctrl_unit('i'), Some(9));
        assert_eq!(ctrl_unit('['), Some(0x1B));
        assert_ne!(vk_for_code(KeyCode::KeyI), vk_for_code(KeyCode::Tab));
        assert_ne!(vk_for_code(KeyCode::BracketLeft), vk_for_code(KeyCode::Escape));
    }

    #[test]
    fn control_state_bits() {
        assert_eq!(control_state(ModifiersState::empty(), false), 0);
        assert_eq!(control_state(ModifiersState::SHIFT, false), SHIFT_PRESSED);
        assert_eq!(
            control_state(ModifiersState::CONTROL | ModifiersState::ALT, true),
            LEFT_CTRL_PRESSED | LEFT_ALT_PRESSED | ENHANCED_KEY
        );
        assert!(is_enhanced(KeyCode::ArrowUp) && !is_enhanced(KeyCode::Enter));
        assert!(is_enhanced(KeyCode::NumpadEnter));
    }

    #[test]
    fn named_fallbacks() {
        assert_eq!(vk_for_named(NamedKey::Enter, KeyLocation::Standard), Some(0x0D));
        assert_eq!(vk_for_named(NamedKey::Escape, KeyLocation::Standard), Some(0x1B));
        assert_eq!(vk_for_named(NamedKey::F24, KeyLocation::Standard), None);
        assert_eq!(vk_for_code(KeyCode::F12), Some(0x7B));
    }
}
