//! Reusable overlay dropdown / popover list for the studio chrome.
//!
//! Draws a bordered panel with a search row, grouped headers and selectable rows using only
//! `OverlayRect` + `OverlayTextLine`. Supports hover, wheel scrolling, type-to-filter and
//! keyboard navigation (Up/Down/PageUp/PageDown/Home/End/Enter/Esc/Backspace).

use winit::keyboard::{Key, NamedKey};

use crate::display::{OverlayRect, OverlayTextLine};
use crate::workspace::chrome;
use crate::workspace::layout::PaneRect;
use crate::workspace::theme::StudioPalette;

/// One entry in a dropdown list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropdownItem {
    /// Non-selectable group header.
    Header(String),
    /// Selectable option. `value` is returned when chosen.
    Option { label: String, value: String, detail: Option<String>, selected: bool },
}

impl DropdownItem {
    #[allow(dead_code)]
    pub fn option(label: impl Into<String>, value: impl Into<String>, selected: bool) -> Self {
        Self::Option { label: label.into(), value: value.into(), detail: None, selected }
    }

    fn is_option(&self) -> bool {
        matches!(self, Self::Option { .. })
    }
}

/// Result of feeding input into a dropdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropdownEvent {
    /// Input was not for the dropdown.
    Ignored,
    /// Input was consumed (hover, scroll, filter edit...), redraw needed.
    Changed,
    /// An option was chosen; the dropdown has closed.
    Selected(String),
    /// The dropdown was dismissed.
    Closed,
}

#[derive(Clone, Debug)]
pub struct Dropdown {
    pub open: bool,
    pub filter: String,
    /// Placeholder shown in the search row when `filter` is empty.
    pub placeholder: String,
    /// Status line shown when there are no visible options (e.g. "Loading...").
    pub empty_hint: String,
    /// Show the search row and filter on typed text.
    pub searchable: bool,
    /// Minimum panel width in cells.
    pub min_chars: usize,
    items: Vec<DropdownItem>,
    /// Indices into `items` that pass the filter (headers included).
    visible: Vec<usize>,
    /// Cursor position in `visible` (always an option row).
    cursor: Option<usize>,
    scroll: usize,
    /// Last rendered panel bounds.
    pub bounds: PaneRect,
    /// Last rendered option rows: (rect, index into `visible`).
    rows: Vec<(PaneRect, usize)>,
    last_page: usize,
}

impl Default for Dropdown {
    fn default() -> Self {
        Self {
            open: false,
            filter: String::new(),
            placeholder: String::new(),
            empty_hint: String::new(),
            searchable: true,
            min_chars: 24,
            items: Vec::new(),
            visible: Vec::new(),
            cursor: None,
            scroll: 0,
            bounds: PaneRect::new(0.0, 0.0, 0.0, 0.0),
            rows: Vec::new(),
            last_page: 0,
        }
    }
}

impl Dropdown {
    pub fn new(placeholder: &str) -> Self {
        Self { placeholder: placeholder.into(), ..Default::default() }
    }

    pub fn open_with(&mut self, items: Vec<DropdownItem>) {
        self.open = true;
        self.filter.clear();
        self.scroll = 0;
        self.set_items(items);
        self.cursor = self.visible.iter().position(|&i| {
            matches!(&self.items[i], DropdownItem::Option { selected: true, .. })
        });
        if self.cursor.is_none() {
            self.cursor = self.first_option();
        }
        self.center_cursor();
    }

    /// Replace items while open (e.g. after a background catalog refresh), keeping the cursor
    /// on the same value when possible.
    pub fn set_items(&mut self, items: Vec<DropdownItem>) {
        let keep = self.cursor_value();
        self.items = items;
        self.refilter();
        if let Some(v) = keep {
            if let Some(pos) = self.visible.iter().position(|&i| {
                matches!(&self.items[i], DropdownItem::Option { value, .. } if *value == v)
            }) {
                self.cursor = Some(pos);
            }
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.rows.clear();
        self.bounds = PaneRect::new(0.0, 0.0, 0.0, 0.0);
    }

    #[allow(dead_code)]
    pub fn visible_items(&self) -> impl Iterator<Item = &DropdownItem> {
        self.visible.iter().map(|&i| &self.items[i])
    }

    pub fn cursor_value(&self) -> Option<String> {
        let idx = *self.visible.get(self.cursor?)?;
        match &self.items[idx] {
            DropdownItem::Option { value, .. } => Some(value.clone()),
            DropdownItem::Header(_) => None,
        }
    }

    fn first_option(&self) -> Option<usize> {
        self.visible.iter().position(|&i| self.items[i].is_option())
    }

    fn refilter(&mut self) {
        let needle = self.filter.to_lowercase();
        self.visible.clear();
        let mut header: Option<usize> = None;
        let mut header_matches = false;
        let mut header_pushed = false;
        for (i, item) in self.items.iter().enumerate() {
            match item {
                DropdownItem::Header(label) => {
                    header = Some(i);
                    header_matches = !needle.is_empty() && label.to_lowercase().contains(&needle);
                    header_pushed = false;
                },
                DropdownItem::Option { label, value, .. } => {
                    let hit = needle.is_empty()
                        || header_matches
                        || label.to_lowercase().contains(&needle)
                        || value.to_lowercase().contains(&needle);
                    if hit {
                        if let (Some(h), false) = (header, header_pushed) {
                            self.visible.push(h);
                            header_pushed = true;
                        }
                        self.visible.push(i);
                    }
                },
            }
        }
        let cursor_ok = self.cursor.is_some_and(|c| {
            self.visible.get(c).is_some_and(|&i| self.items[i].is_option())
        });
        if !cursor_ok {
            self.cursor = self.first_option();
        }
        let max_scroll = self.visible.len().saturating_sub(1);
        self.scroll = self.scroll.min(max_scroll);
    }

    fn move_cursor(&mut self, delta: isize) {
        let options: Vec<usize> =
            (0..self.visible.len()).filter(|&v| self.items[self.visible[v]].is_option()).collect();
        if options.is_empty() {
            self.cursor = None;
            return;
        }
        let cur = self.cursor.and_then(|c| options.iter().position(|&o| o == c)).unwrap_or(0);
        let next = (cur as isize + delta).clamp(0, options.len() as isize - 1) as usize;
        self.cursor = Some(options[next]);
        self.ensure_cursor_visible();
    }

    fn ensure_cursor_visible(&mut self) {
        let Some(c) = self.cursor else { return };
        let page = self.last_page.max(1);
        // Keep the group header above the first option visible when scrolling to the top.
        let top = if c > 0 && !self.items[self.visible[c - 1]].is_option() { c - 1 } else { c };
        if top < self.scroll {
            self.scroll = top;
        } else if c >= self.scroll + page {
            self.scroll = c + 1 - page;
        }
    }

    fn center_cursor(&mut self) {
        let page = self.last_page.max(8);
        self.scroll = self.cursor.map_or(0, |c| c.saturating_sub(page / 2));
    }

    fn choose_cursor(&mut self) -> DropdownEvent {
        match self.cursor_value() {
            Some(v) => {
                self.close();
                DropdownEvent::Selected(v)
            },
            None => DropdownEvent::Changed,
        }
    }

    /// Keyboard input while open. Text input appends to the filter.
    pub fn handle_key(&mut self, key: &Key, ctrl_or_alt: bool) -> DropdownEvent {
        if !self.open {
            return DropdownEvent::Ignored;
        }
        let page = self.last_page.max(1) as isize;
        match key {
            Key::Named(NamedKey::Escape) => {
                self.close();
                return DropdownEvent::Closed;
            },
            Key::Named(NamedKey::Enter) => return self.choose_cursor(),
            Key::Named(NamedKey::ArrowUp) => self.move_cursor(-1),
            Key::Named(NamedKey::ArrowDown) | Key::Named(NamedKey::Tab) => self.move_cursor(1),
            Key::Named(NamedKey::PageUp) => self.move_cursor(-page),
            Key::Named(NamedKey::PageDown) => self.move_cursor(page),
            Key::Named(NamedKey::Home) => self.move_cursor(isize::MIN / 2),
            Key::Named(NamedKey::End) => self.move_cursor(isize::MAX / 2),
            Key::Named(NamedKey::Backspace) | Key::Named(NamedKey::Space) | Key::Character(_)
                if !self.searchable => {},
            Key::Named(NamedKey::Backspace) => {
                if ctrl_or_alt {
                    self.filter.clear();
                } else {
                    self.filter.pop();
                }
                self.refilter();
                self.ensure_cursor_visible();
            },
            Key::Named(NamedKey::Space) => {
                self.filter.push(' ');
                self.refilter();
            },
            Key::Character(c) if !ctrl_or_alt => {
                self.filter.push_str(c);
                self.refilter();
                self.scroll = 0;
                self.ensure_cursor_visible();
            },
            _ => {},
        }
        DropdownEvent::Changed
    }

    /// Left click. Clicking outside the panel dismisses it.
    pub fn handle_click(&mut self, px: f32, py: f32) -> DropdownEvent {
        if !self.open {
            return DropdownEvent::Ignored;
        }
        if !self.bounds.contains(px, py) {
            self.close();
            return DropdownEvent::Closed;
        }
        if let Some(&(_, v)) = self.rows.iter().find(|(r, _)| r.contains(px, py)) {
            self.cursor = Some(v);
            return self.choose_cursor();
        }
        DropdownEvent::Changed
    }

    /// Hover tracking. Returns true when the hovered row changed.
    pub fn handle_hover(&mut self, px: f32, py: f32) -> bool {
        if !self.open {
            return false;
        }
        if let Some(&(_, v)) = self.rows.iter().find(|(r, _)| r.contains(px, py)) {
            if self.cursor != Some(v) {
                self.cursor = Some(v);
                return true;
            }
        }
        false
    }

    /// Wheel scrolling by `lines` (positive = down). Returns true when consumed.
    pub fn handle_scroll(&mut self, px: f32, py: f32, lines: isize) -> bool {
        if !self.open || !self.bounds.contains(px, py) {
            return false;
        }
        let max = self.visible.len().saturating_sub(self.last_page.max(1));
        self.scroll = (self.scroll as isize + lines).clamp(0, max as isize) as usize;
        true
    }

    /// Render below `anchor` (window pixels), clamped inside the window.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        &mut self,
        anchor: PaneRect,
        win_w: f32,
        win_h: f32,
        cw: f32,
        ch: f32,
        pal: &StudioPalette,
        rects: &mut Vec<OverlayRect>,
        text: &mut Vec<OverlayTextLine>,
    ) {
        self.rows.clear();
        if !self.open {
            return;
        }
        let cw = cw.max(1.0);
        let pad = 10.0;
        let row_h = (ch + 6.0).round();
        let longest = self
            .items
            .iter()
            .map(|i| match i {
                DropdownItem::Header(l) => l.chars().count(),
                DropdownItem::Option { label, detail, .. } => {
                    label.chars().count() + detail.as_ref().map_or(0, |d| d.chars().count() + 2)
                },
            })
            .max()
            .unwrap_or(0)
            .max(if self.searchable { self.placeholder.chars().count() + 2 } else { 0 })
            .clamp(self.min_chars, 56);
        let width = ((longest as f32 + 3.0) * cw + pad * 2.0).round().min(win_w - 16.0).max(80.0);
        let x = anchor.x.min(win_w - width - 8.0).max(8.0).round();
        let y = (anchor.y + anchor.height + 4.0).round();
        let search_h = if self.searchable { row_h + 4.0 } else { 0.0 };
        let avail = (win_h - y - 12.0 - search_h - 8.0).max(row_h);
        let page = ((avail / row_h).floor() as usize).clamp(1, 14);
        // Overflowing grouped lists pin the current group header in the first row.
        let pinned = page > 2
            && self.visible.len() > page
            && self.visible.iter().any(|&i| !self.items[i].is_option());
        self.last_page = page - pinned as usize;
        let shown = self.visible.len().clamp(1, page);
        let list_top = if self.searchable { search_h + 5.0 } else { 4.0 };
        let height = (list_top + shown as f32 * row_h + 4.0).round();
        self.bounds = PaneRect::new(x, y, width, height);

        let bg = pal.sidebar_bg;
        let push_rect = |rects: &mut Vec<OverlayRect>, r: PaneRect, color, alpha| {
            rects.push(OverlayRect { x: r.x, y: r.y, width: r.width, height: r.height, color, alpha })
        };
        // Soft drop shadow, border, body.
        push_rect(rects, PaneRect::new(x + 2.0, y + 3.0, width, height), pal.window_bg, 0.55);
        push_rect(rects, PaneRect::new(x - 1.0, y - 1.0, width + 2.0, height + 2.0), pal.border_focus, 1.0);
        push_rect(rects, self.bounds, bg, 1.0);

        // Search row.
        let text_off = ((row_h - ch) * 0.5).round();
        let max_chars = ((width - pad * 2.0) / cw).floor().max(1.0) as usize;
        if self.searchable {
            let sy = y + 2.0;
            let (search_text, search_fg) = if self.filter.is_empty() {
                (self.placeholder.clone(), pal.text_muted)
            } else {
                (format!("{}_", self.filter), pal.text_primary)
            };
            text.push(OverlayTextLine {
                x: x + pad,
                y: sy + text_off + 2.0,
                text: clip(&search_text, max_chars),
                fg: search_fg,
                bg,
            });
            push_rect(rects, PaneRect::new(x, y + search_h, width, 1.0), pal.border, 1.0);
        }

        let list_y = y + list_top;
        if self.visible.is_empty() {
            text.push(OverlayTextLine {
                x: x + pad,
                y: list_y + text_off,
                text: clip(&self.empty_hint, max_chars),
                fg: pal.text_muted,
                bg,
            });
            return;
        }

        let body_page = self.last_page;
        let max_scroll = self.visible.len().saturating_sub(body_page);
        self.scroll = self.scroll.min(max_scroll);
        let (sticky, body_start) = if pinned { self.pinned_header(self.scroll) } else { (None, self.scroll) };
        let rows = sticky.into_iter().chain(body_start..self.visible.len()).take(page);
        let header_fg = chrome::mix(pal.text_muted, bg, 0.2);
        for (row, v) in rows.enumerate() {
            let ry = list_y + row as f32 * row_h;
            let r = PaneRect::new(x + 4.0, ry, width - 8.0, row_h);
            match &self.items[self.visible[v]] {
                DropdownItem::Header(label) => {
                    // Section label: hairline above (except first row), muted small caps text
                    // sitting low in the row so it reads as belonging to the group below.
                    if row > 0 {
                        push_rect(rects, PaneRect::new(x + pad, ry + 2.0, width - pad * 2.0, 1.0), pal.border, 1.0);
                    }
                    text.push(OverlayTextLine {
                        x: x + pad,
                        y: (ry + text_off + 2.0).round(),
                        text: clip(&small_caps(label), max_chars),
                        fg: header_fg,
                        bg,
                    });
                },
                DropdownItem::Option { label, detail, selected, .. } => {
                    let hovered = self.cursor == Some(v);
                    let row_bg = if hovered { pal.pill_active_bg } else { bg };
                    if hovered {
                        push_rect(rects, r, row_bg, 1.0);
                    }
                    if *selected {
                        push_rect(rects, PaneRect::new(r.x, r.y + 4.0, 2.0, r.height - 8.0), pal.accent, 1.0);
                    }
                    let fg = if *selected { pal.accent } else { pal.text_primary };
                    let lx = x + pad + cw;
                    let room = ((x + width - pad - lx) / cw).floor().max(1.0) as usize;
                    let detail_len = detail.as_ref().map_or(0, |d| d.chars().count() + 2);
                    let label_room = room.saturating_sub(detail_len).max(room / 2).max(1);
                    text.push(OverlayTextLine {
                        x: lx,
                        y: ry + text_off,
                        text: clip(label, label_room),
                        fg,
                        bg: row_bg,
                    });
                    if let Some(d) = detail.as_ref().filter(|_| detail_len <= room.saturating_sub(4)) {
                        let dx = (x + width - pad - d.chars().count() as f32 * cw).round();
                        text.push(OverlayTextLine {
                            x: dx,
                            y: ry + text_off,
                            text: d.clone(),
                            fg: pal.text_muted,
                            bg: row_bg,
                        });
                    }
                    self.rows.push((r, v));
                },
            }
        }

        // Scrollbar thumb.
        if self.visible.len() > page {
            let track_h = shown as f32 * row_h;
            let thumb_h = (track_h * body_page as f32 / self.visible.len() as f32).max(12.0);
            let t = self.scroll as f32 / max_scroll.max(1) as f32;
            let ty = list_y + (track_h - thumb_h) * t;
            push_rect(rects, PaneRect::new(x + width - 4.0, ty, 2.0, thumb_h), pal.border_focus, 1.0);
        }
    }
}

impl Dropdown {
    /// Pinned header (index in `visible`) for the list scrolled to `scroll`, and the first body
    /// row. A header at `scroll` itself becomes the pinned row.
    fn pinned_header(&self, scroll: usize) -> (Option<usize>, usize) {
        match self.visible.get(scroll) {
            Some(&i) if !self.items[i].is_option() => (Some(scroll), scroll + 1),
            Some(_) => {
                ((0..scroll).rev().find(|&v| !self.items[self.visible[v]].is_option()), scroll)
            },
            None => (None, scroll),
        }
    }
}

/// Section label style: uppercase with letter spacing for long-ish labels.
fn small_caps(label: &str) -> String {
    label.to_uppercase()
}

fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('~');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<DropdownItem> {
        vec![
            DropdownItem::Header("Claude".into()),
            DropdownItem::option("opus", "claude:opus", false),
            DropdownItem::option("sonnet", "claude:sonnet", true),
            DropdownItem::Header("OpenAI".into()),
            DropdownItem::option("gpt-6", "openai:gpt-6", false),
        ]
    }

    #[test]
    fn opens_on_selected_and_navigates() {
        let mut d = Dropdown::new("Search");
        d.open_with(sample());
        assert_eq!(d.cursor_value().as_deref(), Some("claude:sonnet"));
        d.handle_key(&Key::Named(NamedKey::ArrowDown), false);
        assert_eq!(d.cursor_value().as_deref(), Some("openai:gpt-6"));
        d.handle_key(&Key::Named(NamedKey::ArrowDown), false);
        assert_eq!(d.cursor_value().as_deref(), Some("openai:gpt-6"));
        d.handle_key(&Key::Named(NamedKey::Home), false);
        assert_eq!(d.cursor_value().as_deref(), Some("claude:opus"));
        assert_eq!(
            d.handle_key(&Key::Named(NamedKey::Enter), false),
            DropdownEvent::Selected("claude:opus".into())
        );
        assert!(!d.open);
    }

    #[test]
    fn filter_keeps_headers_of_matches() {
        let mut d = Dropdown::new("Search");
        d.open_with(sample());
        d.handle_key(&Key::Character("gpt".into()), false);
        let vis: Vec<_> = d.visible_items().cloned().collect();
        assert_eq!(vis.len(), 2);
        assert_eq!(vis[0], DropdownItem::Header("OpenAI".into()));
        assert_eq!(d.cursor_value().as_deref(), Some("openai:gpt-6"));
        // Header name match shows the whole group.
        d.handle_key(&Key::Named(NamedKey::Backspace), true);
        d.handle_key(&Key::Character("claude".into()), false);
        assert_eq!(d.visible_items().count(), 3);
        assert_eq!(d.handle_key(&Key::Named(NamedKey::Escape), false), DropdownEvent::Closed);
    }

    #[test]
    fn click_rows_and_outside() {
        let pal = crate::workspace::theme::StudioProfile::default().palette();
        let mut d = Dropdown::new("Search");
        d.open_with(sample());
        let (mut r, mut t) = (Vec::new(), Vec::new());
        d.build(PaneRect::new(100.0, 4.0, 80.0, 20.0), 1200.0, 800.0, 8.0, 16.0, &pal, &mut r, &mut t);
        assert!(!r.is_empty() && !t.is_empty());
        let (row, _) = d.rows[0];
        let (cx, cy) = row.center();
        assert_eq!(d.handle_click(cx, cy), DropdownEvent::Selected("claude:opus".into()));
        d.open_with(sample());
        d.build(PaneRect::new(100.0, 4.0, 80.0, 20.0), 1200.0, 800.0, 8.0, 16.0, &pal, &mut r, &mut t);
        assert_eq!(d.handle_click(5.0, 790.0), DropdownEvent::Closed);
    }

    fn long_grouped() -> Vec<DropdownItem> {
        let mut items = Vec::new();
        for g in ["Anthropic/Claude", "OpenAI"] {
            items.push(DropdownItem::Header(g.into()));
            for i in 0..20 {
                items.push(DropdownItem::option(format!("{g}-{i}"), format!("{g}:{i}"), g == "OpenAI" && i == 15));
            }
        }
        items
    }

    #[test]
    fn headers_render_when_scrolled_into_a_group() {
        let pal = crate::workspace::theme::StudioProfile::default().palette();
        let mut d = Dropdown::new("Search");
        d.open_with(long_grouped());
        let (mut r, mut t) = (Vec::new(), Vec::new());
        // Build twice: the first build learns the page size, open_with centers the selection.
        d.build(PaneRect::new(100.0, 4.0, 80.0, 20.0), 1200.0, 800.0, 8.0, 16.0, &pal, &mut r, &mut t);
        d.open_with(long_grouped());
        t.clear();
        d.build(PaneRect::new(100.0, 4.0, 80.0, 20.0), 1200.0, 800.0, 8.0, 16.0, &pal, &mut r, &mut t);
        assert!(d.scroll > 21, "scrolled past the second header");
        assert!(t.iter().any(|l| l.text == "OPENAI"), "pinned group header is drawn");
        // Pinned header takes a row: clickable rows = page - 1, all options.
        assert_eq!(d.rows.len(), d.last_page);
        assert_eq!(d.cursor_value().as_deref(), Some("OpenAI:15"));
        let selected_drawn = d.rows.iter().any(|&(_, v)| v == d.cursor.unwrap());
        assert!(selected_drawn, "selected row visible below the pinned header");
    }

    #[test]
    fn non_searchable_ignores_typing() {
        let mut d = Dropdown::new("");
        d.searchable = false;
        d.open_with(sample());
        d.handle_key(&Key::Character("gpt".into()), false);
        assert!(d.filter.is_empty());
        assert_eq!(d.visible_items().count(), 5);
    }
}
