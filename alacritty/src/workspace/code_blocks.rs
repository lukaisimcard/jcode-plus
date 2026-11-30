//! Semantic yank of jcode code blocks and diffs (IMP-008).
//!
//! jcode draws fenced code blocks as
//!
//! ```text
//! ┌─ rust
//! │ fn main() {}
//! └─
//! ```
//!
//! and expanded edit diffs as
//!
//! ```text
//! ╭─ diff · +2 -1 · src/x.rs
//! │  9 -     old();
//! │  9 + new_long_line_that_wr
//! │    ↪ aps();
//! ╰─
//! ```
//!
//! Blocks are found by scanning terminal rows for those frames (at any column, so centered
//! layouts and side panels work). Copies are raw: frame gutters and diff line numbers are
//! stripped, `↪` diff continuations and terminal soft wraps (`WRAPLINE`) are joined.
//!
//! Grid access only walks lines inside `topmost_line..=bottommost_line`. Mouse positions are
//! mapped to cells with [`copy_media::cell_at`] (rejects points outside the pane) and then
//! clamped with [`crate::event::clamp_to_grid`] before they are turned into a row index.

use winit::event_loop::EventLoopProxy;
use winit::window::WindowId;

use alacritty_terminal::grid::Dimensions;
use alacritty_terminal::index::{Column, Line, Point};
use alacritty_terminal::term::Term;
use alacritty_terminal::term::cell::Flags;

use crate::display::{OverlayTextLine, SizeInfo, WorkspaceRenderOverlay};
use crate::event::{Event, EventType};
use crate::workspace::copy_media::cell_at;
use crate::workspace::layout::{PaneId, PaneRect};
use crate::workspace::theme::StudioPalette;
use crate::workspace::{PaneKind, Workspace, chrome};

/// Rows scanned around the point of interest (bounds memory on huge scrollback).
const SCAN_WINDOW: i32 = 3000;

/// Badge label drawn after each visible block header.
const BADGE_LABEL: &str = " copy ";

/// One terminal row as characters, one entry per column (`'\0'` for wide-char spacers).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextRow {
    pub chars: Vec<char>,
    /// The row soft-wraps into the next one (`WRAPLINE` on its last cell).
    pub wrapped: bool,
}

impl TextRow {
    #[cfg(test)]
    pub fn from_str(s: &str) -> Self {
        Self { chars: s.chars().collect(), wrapped: false }
    }

    fn at(&self, col: usize, c: char) -> bool {
        self.chars.get(col) == Some(&c)
    }

    /// Text from `col` to the end of the row, spacers removed, trailing blanks trimmed.
    fn text_from(&self, col: usize) -> String {
        let s: String = self.chars.iter().skip(col).filter(|&&c| c != '\0').collect();
        s.trim_end().to_string()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlockKind {
    Code { lang: Option<String> },
    Diff,
}

/// A detected block; `header`/`end` are row indices into the scanned rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeBlock {
    pub kind: BlockKind,
    pub header: usize,
    /// Last row of the block (footer, or last body row when unterminated).
    pub end: usize,
    /// Column of the frame corner.
    pub col: usize,
    /// Column just past the header text (badge position).
    pub header_end_col: usize,
    pub text: String,
}

impl CodeBlock {
    pub fn describe(&self) -> String {
        let lines = if self.text.is_empty() { 0 } else { self.text.lines().count() };
        match &self.kind {
            BlockKind::Code { lang: Some(lang) } => format!("{lang} block ({lines} lines)"),
            BlockKind::Code { lang: None } => format!("code block ({lines} lines)"),
            BlockKind::Diff => {
                let add = self.text.lines().filter(|l| l.starts_with('+')).count();
                let del = self.text.lines().filter(|l| l.starts_with('-')).count();
                format!("diff (+{add} -{del})")
            },
        }
    }
}

/// Frame header in `row`: corner column, kind and header end column.
fn find_header(row: &TextRow) -> Option<(usize, BlockKind, usize)> {
    let n = row.chars.len();
    for col in 0..n.saturating_sub(1) {
        let corner = row.chars[col];
        if (corner != '┌' && corner != '╭') || !row.at(col + 1, '─') {
            continue;
        }
        let rest = row.text_from(col + 2);
        let header_end_col = col + 2 + rest.chars().count();
        if corner == '┌' {
            // Code frames are "┌─ <lang> ". Tables use "┌───┬", which has no space here.
            if !row.at(col + 2, ' ') {
                continue;
            }
            let lang = rest.split_whitespace().next().filter(|l| *l != "code").map(str::to_string);
            return Some((col, BlockKind::Code { lang }, header_end_col));
        }
        if rest.trim_start().starts_with("diff") {
            return Some((col, BlockKind::Diff, header_end_col));
        }
    }
    None
}

/// Body row content after the `│` gutter at `col` (`None` when the row is not a body row).
fn body(row: &TextRow, col: usize) -> Option<String> {
    if !row.at(col, '│') {
        return None;
    }
    match row.chars.get(col + 1) {
        None => Some(String::new()),
        Some(' ') => {
            let s: String = row.chars.iter().skip(col + 2).filter(|&&c| c != '\0').collect();
            Some(s)
        },
        Some(_) => None,
    }
}

fn is_footer(row: &TextRow, col: usize, kind: &BlockKind) -> bool {
    let corner = if matches!(kind, BlockKind::Diff) { '╰' } else { '└' };
    row.at(col, corner) && row.at(col + 1, '─')
}

/// Parse one diff body row into `out` (`+src` / `-src`, `↪` continuations joined).
fn push_diff_row(out: &mut Vec<String>, raw: &str) {
    let s = raw.trim_end();
    let t = s.trim_start();
    if let Some(cont) = t.strip_prefix('↪') {
        let cont = cont.strip_prefix(' ').unwrap_or(cont);
        match out.last_mut() {
            Some(last) => last.push_str(cont),
            None => out.push(cont.to_string()),
        }
        return;
    }
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    let after = &t[digits..];
    for sign in ['+', '-'] {
        let tag = [' ', sign];
        let mut chars = after.chars();
        if digits > 0 && chars.next() == Some(tag[0]) && chars.next() == Some(tag[1]) {
            let content = chars.as_str();
            let content = content.strip_prefix(' ').unwrap_or(content);
            out.push(format!("{sign}{content}"));
            return;
        }
    }
    if !t.is_empty() {
        out.push(t.to_string());
    }
}

/// All code/diff blocks in `rows`, top to bottom.
pub fn find_blocks(rows: &[TextRow]) -> Vec<CodeBlock> {
    let mut blocks = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        let Some((col, kind, header_end_col)) = find_header(&rows[i]) else {
            i += 1;
            continue;
        };
        let header = i;
        let mut lines: Vec<String> = Vec::new();
        let mut end = header;
        let mut j = header + 1;
        while j < rows.len() {
            let row = &rows[j];
            if is_footer(row, col, &kind) {
                end = j;
                j += 1;
                break;
            }
            let Some(mut content) = body(row, col) else { break };
            // Terminal soft wrap: the logical line continues on the next row.
            let mut k = j;
            while rows[k].wrapped && k + 1 < rows.len() {
                k += 1;
                content.push_str(&rows[k].chars.iter().filter(|&&c| c != '\0').collect::<String>());
            }
            match kind {
                BlockKind::Diff => push_diff_row(&mut lines, &content),
                BlockKind::Code { .. } => lines.push(content.trim_end().to_string()),
            }
            end = k;
            j = k + 1;
        }
        blocks.push(CodeBlock { kind, header, end, col, header_end_col, text: lines.join("\n") });
        i = j.max(header + 1);
    }
    blocks
}

/// Snapshot rows `from..=to` (grid lines), clamped to the grid.
pub fn grid_rows<T>(term: &Term<T>, from: Line, to: Line) -> (Line, Vec<TextRow>) {
    let grid = term.grid();
    let from = from.max(grid.topmost_line());
    let to = to.min(grid.bottommost_line());
    let mut rows = Vec::new();
    let mut line = from;
    while line <= to {
        let row = &grid[line];
        let mut chars = Vec::with_capacity(row.len());
        for cell in row {
            let spacer = cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
            chars.push(if spacer { '\0' } else { cell.c });
        }
        let wrapped = row.last().is_some_and(|c| c.flags.contains(Flags::WRAPLINE));
        rows.push(TextRow { chars, wrapped });
        line += 1;
    }
    (from, rows)
}

/// Clickable "copy" badge of a visible block header.
#[derive(Clone, Copy, Debug)]
pub struct CodeBadge {
    pub pane: PaneId,
    pub rect: PaneRect,
    /// Grid line of the block header.
    pub header: Line,
}

fn set_clipboard_text(text: &str) -> bool {
    #[cfg(windows)]
    {
        use copypasta::ClipboardProvider;
        copypasta::ClipboardContext::new()
            .ok()
            .and_then(|mut c| c.set_contents(text.to_owned()).ok())
            .is_some()
    }
    #[cfg(not(windows))]
    {
        let _ = text;
        false
    }
}

fn toast(proxy: &EventLoopProxy<Event>, window_id: WindowId, msg: String) {
    let _ = proxy.send_event(Event::new(EventType::WorkspaceToast(Some(msg)), window_id));
}

pub fn copy_block(block: Option<CodeBlock>, none_msg: &str, window_id: WindowId, proxy: &EventLoopProxy<Event>) {
    let msg = match block {
        Some(b) if b.text.is_empty() => format!("The {} is empty", b.describe()),
        Some(b) if set_clipboard_text(&b.text) => format!("Copied {}", b.describe()),
        Some(_) => "Could not open the clipboard".to_string(),
        None => none_msg.to_string(),
    };
    toast(proxy, window_id, msg);
}

impl Workspace {
    /// Blocks in the focused (or any) terminal pane, oldest first.
    pub fn all_code_blocks(&mut self) -> Vec<CodeBlock> {
        let Some(tp) = self.focused_or_any_terminal_pane_mut() else { return Vec::new() };
        let term = tp.terminal.lock();
        let bottom = term.grid().bottommost_line();
        let (_, rows) = grid_rows(&term, bottom - SCAN_WINDOW, bottom);
        find_blocks(&rows)
    }

    /// Last block in the focused (or any) terminal pane.
    pub fn last_code_block(&mut self) -> Option<CodeBlock> {
        self.all_code_blocks().pop()
    }

    /// Block under the mouse, if any.
    pub fn code_block_under_mouse(&self, window_size: &SizeInfo) -> Option<CodeBlock> {
        let (px, py) = self.hover_pos?;
        let (cw, ch) = (window_size.cell_width(), window_size.cell_height());
        let (id, origin, size) = if self.is_stock_single_terminal() {
            (self.active_pane_id(), (0.0, 0.0), *window_size)
        } else {
            let &(id, outer) = self.last_pane_rects.iter().find(|(_, r)| r.contains(px, py))?;
            let inner = self.pane_inner_rect(outer, ch);
            (id, (inner.x, inner.y), inner.to_size_info(cw, ch))
        };
        let PaneKind::Terminal(tp) = &self.panes.get(&id)?.kind else { return None };
        let (col, vis_line) = cell_at(px, py, origin, &size)?;
        let term = tp.terminal.lock();
        let offset = term.grid().display_offset() as i32;
        let point = Point::new(Line(vis_line as i32 - offset), Column(col));
        let point = crate::event::clamp_to_grid(&term, point);
        let (first, rows) =
            grid_rows(&term, point.line - SCAN_WINDOW, point.line + SCAN_WINDOW);
        let idx = usize::try_from((point.line - first).0).ok()?;
        find_blocks(&rows).into_iter().find(|b| b.header <= idx && idx <= b.end)
    }

    /// `copy_last_code_block` keybind.
    pub fn copy_last_code_block_action(&mut self, window_id: WindowId, proxy: &EventLoopProxy<Event>) {
        let block = self.last_code_block();
        copy_block(block, "No code block or diff in this terminal", window_id, proxy);
    }

    /// `copy_code_block_at_mouse` keybind.
    pub fn copy_code_block_at_mouse_action(
        &mut self,
        window_size: &SizeInfo,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) {
        let block = self.code_block_under_mouse(window_size);
        copy_block(block, "No code block or diff under the mouse", window_id, proxy);
    }

    /// Click on a block's "copy" badge. `true` when consumed.
    pub fn code_badge_click(
        &mut self,
        px: f32,
        py: f32,
        window_id: WindowId,
        proxy: &EventLoopProxy<Event>,
    ) -> bool {
        let Some(badge) = self.code_badges.iter().find(|b| b.rect.contains(px, py)).copied() else {
            return false;
        };
        let block = self.panes.get(&badge.pane).and_then(|pane| match &pane.kind {
            PaneKind::Terminal(tp) => {
                let term = tp.terminal.lock();
                let (_, rows) = grid_rows(&term, badge.header, badge.header + SCAN_WINDOW);
                find_blocks(&rows).into_iter().find(|b| b.header == 0)
            },
            PaneKind::Info(_) => None,
        });
        copy_block(block, "That block scrolled away", window_id, proxy);
        true
    }

    /// Draw a "copy" badge after every visible block header.
    pub(super) fn build_code_badges(
        &mut self,
        window_size: &SizeInfo,
        pal: &StudioPalette,
        overlay: &mut WorkspaceRenderOverlay,
    ) {
        self.code_badges.clear();
        let (tcw, tch) = (window_size.cell_width(), window_size.cell_height());
        let (ucw, uch) = self.ui_metrics(window_size);
        if tcw <= 0.0 || tch <= 0.0 || ucw <= 0.0 {
            return;
        }
        let badge_w = (BADGE_LABEL.chars().count() as f32 * ucw).round();
        let badge_h = uch.min(tch).round();
        let mut badges = Vec::new();
        for &(id, outer) in &self.last_pane_rects {
            let Some(PaneKind::Terminal(tp)) = self.panes.get(&id).map(|p| &p.kind) else { continue };
            let inner = self.pane_inner_rect(outer, tch);
            let size = inner.to_size_info(tcw, tch);
            let term = tp.terminal.lock();
            let offset = term.grid().display_offset() as i32;
            let top = Line(-offset);
            let (first, rows) = grid_rows(&term, top, top + (term.screen_lines() as i32 - 1));
            drop(term);
            let vis0 = (first - top).0.max(0) as usize;
            for (i, row) in rows.iter().enumerate() {
                let Some((_, _, end_col)) = find_header(row) else { continue };
                let x = (inner.x + size.padding_x() + (end_col + 1) as f32 * tcw).round();
                let y = inner.y + size.padding_y() + (vis0 + i) as f32 * tch;
                let y = (y + (tch - badge_h) * 0.5).round();
                if x + badge_w > inner.x + inner.width || y + badge_h > inner.y + inner.height {
                    continue;
                }
                badges.push(CodeBadge {
                    pane: id,
                    rect: PaneRect::new(x, y, badge_w, badge_h),
                    header: first + i as i32,
                });
            }
        }
        for b in &badges {
            let hover = chrome::is_hover(self.hover_pos, b.rect);
            let bg = if hover { pal.pill_active_bg } else { pal.pill_bg };
            chrome::rounded_outline(&mut overlay.rects, b.rect, pal.border, bg);
            overlay.text.push(OverlayTextLine {
                x: b.rect.x,
                y: (b.rect.y + (b.rect.height - uch) * 0.5).round(),
                text: BADGE_LABEL.to_string(),
                fg: if hover { pal.accent } else { pal.text_muted },
                bg,
            });
        }
        self.code_badges = badges;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(lines: &[&str]) -> Vec<TextRow> {
        lines.iter().map(|l| TextRow::from_str(l)).collect()
    }

    #[test]
    fn code_block_strips_frame_and_keeps_indent() {
        let r = rows(&[
            "some prose",
            "  ┌─ rust ",
            "  │ fn main() {",
            "  │     println!(\"hi\");   ",
            "  │",
            "  │ }",
            "  └─",
            "after",
        ]);
        let b = find_blocks(&r);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].kind, BlockKind::Code { lang: Some("rust".into()) });
        assert_eq!((b[0].header, b[0].end, b[0].col), (1, 6, 2));
        assert_eq!(b[0].text, "fn main() {\n    println!(\"hi\");\n\n}");
        assert_eq!(b[0].header_end_col, 9);
        assert_eq!(b[0].describe(), "rust block (4 lines)");
    }

    #[test]
    fn unlabeled_unterminated_and_tables() {
        let r = rows(&["┌─ ", "│ a", "│ b", "┌───┬───┐", "│ x │ y │"]);
        let b = find_blocks(&r);
        // The table row stops the block, and is not itself a code header.
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].kind, BlockKind::Code { lang: None });
        assert_eq!(b[0].text, "a\nb");
        assert_eq!(b[0].end, 2);
    }

    #[test]
    fn last_of_several_blocks() {
        let r = rows(&["┌─ sh", "│ ls", "└─", "text", "┌─ py", "│ print(1)", "└─"]);
        let b = find_blocks(&r);
        assert_eq!(b.len(), 2);
        assert_eq!(b.last().unwrap().text, "print(1)");
    }

    #[test]
    fn diff_strips_numbers_and_joins_continuations() {
        let r = rows(&[
            "╭─ diff · +2 -1 · src/example.rs",
            "│  9 -     old_value();",
            "│  9 + let v = \"abcdefgh",
            "│    ↪ ijkl\";",
            "│ 10 +         nested();",
            "╰─",
        ]);
        let b = find_blocks(&r);
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].kind, BlockKind::Diff);
        assert_eq!(b[0].text, "-    old_value();\n+let v = \"abcdefghijkl\";\n+        nested();");
        assert_eq!(b[0].describe(), "diff (+2 -1)");
    }

    #[test]
    fn non_diff_rounded_frames_are_ignored() {
        let r = rows(&["╭─ Usage ─────╮", "│ 42 tokens   │", "╰─────────────╯"]);
        assert!(find_blocks(&r).is_empty());
    }

    #[test]
    fn soft_wrapped_rows_are_joined() {
        let mut r = rows(&["┌─ txt", "│ abcdef", "ghi", "│ next", "└─"]);
        r[1].wrapped = true;
        let b = find_blocks(&r);
        assert_eq!(b[0].text, "abcdefghi\nnext");
        assert_eq!(b[0].end, 4);
    }

    #[test]
    fn wide_char_spacers_are_skipped() {
        let mut r = rows(&["┌─ md", "│ 日X", "└─"]);
        r[1].chars.insert(3, '\0');
        assert_eq!(find_blocks(&r)[0].text, "日X");
    }

    #[test]
    fn wrapped_last_row_does_not_overrun() {
        let mut r = rows(&["┌─ txt", "│ abc"]);
        r[1].wrapped = true;
        assert_eq!(find_blocks(&r)[0].text, "abc");
    }

    /// Real terminal: soft-wrapped code line in scrollback, read through `grid_rows`.
    #[test]
    fn grid_scan_unwraps_soft_wrapped_lines() {
        use alacritty_terminal::event::VoidListener;
        use alacritty_terminal::term::test::TermSize;
        use alacritty_terminal::term::Config;
        use alacritty_terminal::vte::ansi::Processor;

        let mut term = Term::new(Config::default(), &TermSize::new(12, 4), VoidListener);
        let mut parser: Processor = Processor::new();
        let out = "┌─ sh\r\n│ echo 0123456789\r\n│ ls\r\n└─\r\nprompt> ";
        parser.advance(&mut term, out.as_bytes());

        let grid = term.grid();
        let (first, rows) = grid_rows(&term, grid.topmost_line(), grid.bottommost_line());
        assert_eq!(first, grid.topmost_line());
        let blocks = find_blocks(&rows);
        assert_eq!(blocks.len(), 1, "{rows:?}");
        assert_eq!(blocks[0].text, "echo 0123456789\nls");

        // Out-of-range requests are clamped, never index past the grid.
        let (_, none) = grid_rows(&term, Line(10_000), Line(20_000));
        assert!(none.is_empty());
        let (_, all) = grid_rows(&term, Line(-10_000), Line(10_000));
        assert_eq!(all.len(), grid.total_lines());
    }
}
