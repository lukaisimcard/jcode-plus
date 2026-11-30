//! Numbered code block / diff picker (IMP-008).
//!
//! Lists the jcode code blocks and diffs of the focused terminal (newest first, numbered),
//! and copies the chosen one raw. Digits 1-9 pick directly; arrows, Enter, wheel and mouse
//! work like the other dropdowns. Detection and copying live in [`code_blocks`].

use winit::event::MouseScrollDelta;
use winit::event_loop::EventLoopProxy;
use winit::keyboard::{Key, ModifiersState};
use winit::window::WindowId;

use crate::display::{SizeInfo, WorkspaceRenderOverlay};
use crate::event::Event;
use crate::workspace::Workspace;
use crate::workspace::code_blocks::{self, CodeBlock};
use crate::workspace::dropdown::{Dropdown, DropdownEvent, DropdownItem};
use crate::workspace::layout::PaneRect;
use crate::workspace::theme::StudioPalette;

/// Most blocks listed (newest first).
const MAX_BLOCKS: usize = 40;

/// Preview characters of a block's first line.
const PREVIEW_CHARS: usize = 40;

#[derive(Debug)]
pub struct CodePicker {
    pub dropdown: Dropdown,
    /// Blocks listed, newest first (item value = index).
    blocks: Vec<CodeBlock>,
    /// Character of the chord that opened the picker (its release is swallowed).
    shortcut_down: Option<String>,
    cursor: (f32, f32),
}

impl Default for CodePicker {
    fn default() -> Self {
        let mut dropdown = Dropdown::new("");
        dropdown.searchable = false;
        dropdown.min_chars = 44;
        dropdown.empty_hint = "No code blocks or diffs in this terminal".into();
        Self { dropdown, blocks: Vec::new(), shortcut_down: None, cursor: (0.0, 0.0) }
    }
}

/// First non-empty line of `text`, trimmed and shortened to `max` characters.
fn preview(text: &str, max: usize) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    let line = line.trim_start_matches(['+', '-']).trim();
    if line.chars().count() <= max {
        line.to_string()
    } else {
        let mut s: String = line.chars().take(max.saturating_sub(1)).collect();
        s.push('\u{2026}');
        s
    }
}

/// Dropdown rows for `blocks` (newest first). Numbers 1-9 are the digit shortcuts.
pub fn items(blocks: &[CodeBlock]) -> Vec<DropdownItem> {
    blocks
        .iter()
        .enumerate()
        .map(|(i, b)| {
            let num = if i < 9 { format!("{}", i + 1) } else { " ".to_string() };
            DropdownItem::Option {
                label: format!("{num}  {}", preview(&b.text, PREVIEW_CHARS)),
                value: i.to_string(),
                detail: Some(b.describe()),
                selected: false,
            }
        })
        .collect()
}

/// Digit shortcut: `1`..`9` -> block index.
fn digit_index(key: &Key) -> Option<usize> {
    let Key::Character(c) = key else { return None };
    let d = c.chars().next()?.to_digit(10)?;
    (1..=9).contains(&d).then(|| d as usize - 1)
}

impl CodePicker {
    pub fn is_open(&self) -> bool {
        self.dropdown.open
    }

    fn open_with(&mut self, mut blocks: Vec<CodeBlock>) {
        blocks.reverse();
        blocks.truncate(MAX_BLOCKS);
        self.dropdown.open_with(items(&blocks));
        self.blocks = blocks;
    }

    fn close(&mut self) {
        self.dropdown.close();
        self.blocks.clear();
    }

    /// Block chosen by a dropdown value; closes the picker.
    fn take(&mut self, value: &str) -> Option<CodeBlock> {
        let block = value.parse::<usize>().ok().and_then(|i| self.blocks.get(i).cloned());
        self.close();
        block
    }
}

impl Workspace {
    /// `copy_code_block_picker` keybind: open (or close) the numbered block list.
    pub fn toggle_code_picker(&mut self, opener: Option<String>) {
        self.code_picker.shortcut_down = opener;
        if self.code_picker.is_open() {
            self.code_picker.close();
            return;
        }
        let blocks = self.all_code_blocks();
        self.code_picker.open_with(blocks);
    }

    /// Keybind entry point. The stock single-terminal layout draws no overlay, so there the
    /// picker degrades to copying the newest block.
    pub fn code_picker_action(
        &mut self,
        opener: Option<String>,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) {
        if self.is_stock_single_terminal() {
            self.copy_last_code_block_action(window_id, proxy);
        } else {
            self.toggle_code_picker(opener);
        }
    }

    /// Key press while open. `true` when consumed.
    pub fn code_picker_key(
        &mut self,
        key: &Key,
        mods: &ModifiersState,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) -> bool {
        if !self.code_picker.is_open() {
            return false;
        }
        let plain = !(mods.control_key() || mods.alt_key() || mods.super_key());
        if let Some(i) = digit_index(key).filter(|_| plain) {
            if i < self.code_picker.blocks.len() {
                let block = self.code_picker.take(&i.to_string());
                code_blocks::copy_block(block, "That block is gone", window_id, proxy);
            }
            return true;
        }
        match self.code_picker.dropdown.handle_key(key, !plain) {
            DropdownEvent::Selected(v) => {
                let block = self.code_picker.take(&v);
                code_blocks::copy_block(block, "That block is gone", window_id, proxy);
            },
            DropdownEvent::Closed => self.code_picker.close(),
            DropdownEvent::Changed | DropdownEvent::Ignored => {},
        }
        // Modal: nothing reaches the terminal while the list is open.
        true
    }

    /// Swallow the release of the key that opened the picker (kitty / win32-input would
    /// forward it to jcode).
    pub fn code_picker_key_release(&mut self, key: &Key) -> bool {
        let hit = matches!((&self.code_picker.shortcut_down, key),
            (Some(k), Key::Character(c)) if c.eq_ignore_ascii_case(k));
        if hit {
            self.code_picker.shortcut_down = None;
        }
        hit
    }

    /// Left press. `true` when consumed (clicks outside close the list).
    pub fn code_picker_click(
        &mut self,
        px: f32,
        py: f32,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) -> bool {
        match self.code_picker.dropdown.handle_click(px, py) {
            DropdownEvent::Ignored => false,
            DropdownEvent::Selected(v) => {
                let block = self.code_picker.take(&v);
                code_blocks::copy_block(block, "That block is gone", window_id, proxy);
                true
            },
            DropdownEvent::Closed => {
                self.code_picker.close();
                true
            },
            DropdownEvent::Changed => true,
        }
    }

    /// Cursor tracking. `true` when a redraw is needed.
    pub fn code_picker_hover(&mut self, px: f32, py: f32) -> bool {
        self.code_picker.cursor = (px, py);
        self.code_picker.dropdown.handle_hover(px, py)
    }

    /// Wheel. `true` when consumed.
    pub fn code_picker_scroll(&mut self, delta: MouseScrollDelta) -> bool {
        if !self.code_picker.is_open() {
            return false;
        }
        let lines = match delta {
            MouseScrollDelta::LineDelta(_, y) => -(y.round() as isize) * 2,
            MouseScrollDelta::PixelDelta(pos) => -(pos.y / 16.0).round() as isize,
        };
        let (x, y) = self.code_picker.cursor;
        self.code_picker.dropdown.handle_scroll(x, y, lines);
        true
    }

    /// Draw the list near the top center of the window.
    pub fn build_code_picker(
        &mut self,
        window_size: &SizeInfo,
        pal: &StudioPalette,
        overlay: &mut WorkspaceRenderOverlay,
    ) {
        if !self.code_picker.is_open() {
            return;
        }
        let (cw, ch) = self.ui_metrics(window_size);
        let (win_w, win_h) = (window_size.width(), window_size.height());
        // Dropdown width is about (min_chars + 3) cells; center it.
        let est_w = (self.code_picker.dropdown.min_chars as f32 + 8.0) * cw.max(1.0);
        let x = ((win_w - est_w) * 0.5).max(8.0).round();
        let y = (win_h * 0.18).round();
        let anchor = PaneRect::new(x, y, est_w, 0.0);
        self.code_picker.dropdown.build(anchor, win_w, win_h, cw, ch, pal, &mut overlay.rects, &mut overlay.text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::code_blocks::BlockKind;

    fn block(text: &str, kind: BlockKind) -> CodeBlock {
        CodeBlock { kind, header: 0, end: 0, col: 0, header_end_col: 0, text: text.into() }
    }

    #[test]
    fn newest_first_numbered_with_preview() {
        let mut p = CodePicker::default();
        let rust = BlockKind::Code { lang: Some("rust".into()) };
        let blocks = vec![
            block("ls -la", BlockKind::Code { lang: Some("sh".into()) }),
            block("\n  fn main() {}\n", rust),
            block("-old();\n+new();", BlockKind::Diff),
        ];
        p.open_with(blocks);
        assert!(p.is_open());
        let labels: Vec<String> = p
            .dropdown
            .visible_items()
            .map(|i| match i {
                DropdownItem::Option { label, detail, .. } => format!("{label} | {}", detail.clone().unwrap()),
                DropdownItem::Header(h) => h.clone(),
            })
            .collect();
        assert_eq!(labels, [
            "1  old(); | diff (+1 -1)",
            "2  fn main() {} | rust block (2 lines)",
            "3  ls -la | sh block (1 lines)",
        ]);
        assert_eq!(p.take("1").unwrap().text, "\n  fn main() {}\n");
        assert!(!p.is_open());
    }

    #[test]
    fn digits_and_preview_clip() {
        assert_eq!(digit_index(&Key::Character("1".into())), Some(0));
        assert_eq!(digit_index(&Key::Character("9".into())), Some(8));
        assert_eq!(digit_index(&Key::Character("0".into())), None);
        assert_eq!(digit_index(&Key::Character("a".into())), None);
        let long = "x".repeat(100);
        let p = preview(&long, 10);
        assert_eq!(p.chars().count(), 10);
        assert!(p.ends_with('\u{2026}'));
        assert_eq!(preview("", 10), "");
    }

    #[test]
    fn only_first_nine_get_numbers() {
        let blocks: Vec<CodeBlock> =
            (0..12).map(|i| block(&format!("b{i}"), BlockKind::Code { lang: None })).collect();
        let it = items(&blocks);
        let label = |i: usize| match &it[i] {
            DropdownItem::Option { label, .. } => label.clone(),
            DropdownItem::Header(h) => h.clone(),
        };
        assert!(label(8).starts_with("9  "));
        assert!(label(9).starts_with("   "));
    }
}
