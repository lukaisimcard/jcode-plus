//! Kitty graphics protocol and terminal notification support.
//!
//! The VTE parser drops APC sequences and unknown OSC sequences, so the event loop routes PTY
//! bytes through [`interceptor::Interceptor`] first. Intercepted Kitty graphics commands end up in
//! [`GraphicsState`], which owns all decoded images and their placements.

pub mod interceptor;
pub mod placeholder;
#[cfg(test)]
mod term_tests;

use std::collections::HashMap;
use std::fmt::{self, Write as _};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::Arc;

use base64::Engine;
use base64::alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

/// Base64 engine accepting both padded and unpadded input.
const B64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Maximum decoded RGBA size of a single image.
const MAX_IMAGE_BYTES: usize = 128 << 20;

/// Maximum RGBA bytes stored across all images before old ones are evicted.
const MAX_TOTAL_BYTES: usize = 320 << 20;

/// Maximum size of a (possibly chunked) base64 payload.
const MAX_PAYLOAD_BYTES: usize = 192 << 20;

/// Maximum number of placements kept alive.
const MAX_PLACEMENTS: usize = 4096;

/// Largest image dimension accepted.
const MAX_DIMENSION: u32 = 16384;

/// Decoded image ready for upload to the GPU.
#[derive(Clone, PartialEq, Eq)]
pub struct KittyImageFrame {
    pub id: u32,
    pub width: u32,
    pub height: u32,
    /// Changes whenever the image data for `id` is replaced.
    pub revision: u64,
    /// Non-premultiplied RGBA8 pixels, `width * height * 4` bytes.
    pub rgba: Arc<Vec<u8>>,
}

impl fmt::Debug for KittyImageFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KittyImageFrame")
            .field("id", &self.id)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("revision", &self.revision)
            .field("bytes", &self.rgba.len())
            .finish()
    }
}

/// Visible part of an image placement, in viewport cell coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VisibleImagePlacement {
    pub image_id: u32,
    pub placement_id: u32,
    /// Leftmost viewport column.
    pub col: usize,
    /// Topmost viewport line (0 is the top of the visible screen).
    pub line: usize,
    /// Width in cells.
    pub cols: usize,
    /// Height in cells.
    pub rows: usize,
    /// Source rectangle inside the image, in pixels.
    pub src_x: u32,
    pub src_y: u32,
    pub src_w: u32,
    pub src_h: u32,
    /// Negative values are drawn below text, others above it.
    pub z_index: i32,
}

/// Everything required to draw images for the current frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RenderableGraphics {
    /// Images referenced by at least one entry in `placements`.
    pub images: Vec<KittyImageFrame>,
    /// Placements sorted by z-index, then creation order.
    pub placements: Vec<VisibleImagePlacement>,
}

impl RenderableGraphics {
    pub fn is_empty(&self) -> bool {
        self.placements.is_empty()
    }
}

/// Parsed Kitty graphics command (`ESC _ G <keys> ; <payload> ESC \`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    pub action: u8,
    pub quiet: u8,
    pub format: u32,
    pub medium: u8,
    pub compression: u8,
    pub width: u32,
    pub height: u32,
    pub id: u32,
    pub number: u32,
    pub placement_id: u32,
    pub more: bool,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    pub x_offset: u32,
    pub y_offset: u32,
    pub cols: u32,
    pub rows: u32,
    pub no_cursor_move: bool,
    pub virtual_placement: bool,
    pub z_index: i32,
    pub delete: u8,
    pub size: u32,
    pub offset: u32,
    /// Raw base64 payload.
    pub payload: Vec<u8>,
}

impl Default for Command {
    fn default() -> Self {
        Self {
            action: b't',
            quiet: 0,
            format: 32,
            medium: b'd',
            compression: 0,
            width: 0,
            height: 0,
            id: 0,
            number: 0,
            placement_id: 0,
            more: false,
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            x_offset: 0,
            y_offset: 0,
            cols: 0,
            rows: 0,
            no_cursor_move: false,
            virtual_placement: false,
            z_index: 0,
            delete: b'a',
            size: 0,
            offset: 0,
            payload: Vec::new(),
        }
    }
}

/// Parse the APC body following the leading `G`.
pub fn parse_command(apc: &[u8]) -> Command {
    let (keys, payload) = match apc.iter().position(|&b| b == b';') {
        Some(pos) => (&apc[..pos], &apc[pos + 1..]),
        None => (apc, &[][..]),
    };

    let mut cmd = Command::default();
    for kv in keys.split(|&b| b == b',') {
        if kv.len() < 3 || kv[1] != b'=' {
            continue;
        }
        let (key, val) = (kv[0], &kv[2..]);
        let num = parse_num(val);
        let unum = num.clamp(0, u32::MAX as i64) as u32;
        match key {
            b'a' => cmd.action = val[0],
            b'q' => cmd.quiet = unum.min(2) as u8,
            b'f' => cmd.format = unum,
            b't' => cmd.medium = val[0],
            b'o' => cmd.compression = val[0],
            b's' => cmd.width = unum,
            b'v' => cmd.height = unum,
            b'i' => cmd.id = unum,
            b'I' => cmd.number = unum,
            b'p' => cmd.placement_id = unum,
            b'm' => cmd.more = num == 1,
            b'x' => cmd.x = unum,
            b'y' => cmd.y = unum,
            b'w' => cmd.w = unum,
            b'h' => cmd.h = unum,
            b'X' => cmd.x_offset = unum,
            b'Y' => cmd.y_offset = unum,
            b'c' => cmd.cols = unum,
            b'r' => cmd.rows = unum,
            b'C' => cmd.no_cursor_move = num == 1,
            b'U' => cmd.virtual_placement = num == 1,
            b'z' => cmd.z_index = num.clamp(i32::MIN as i64, i32::MAX as i64) as i32,
            b'd' => cmd.delete = val[0],
            b'S' => cmd.size = unum,
            b'O' => cmd.offset = unum,
            _ => (),
        }
    }
    cmd.payload = payload.to_vec();
    cmd
}

fn parse_num(val: &[u8]) -> i64 {
    std::str::from_utf8(val).ok().and_then(|s| s.parse().ok()).unwrap_or(0)
}

/// Cursor location used to anchor and delete placements.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CursorPosition {
    /// Screen line of the cursor (0 is the top of the active area).
    pub line: i32,
    pub col: usize,
    /// 0 for the primary screen, 1 for the alternate screen.
    pub screen: usize,
}

/// Effects of a graphics command the terminal has to apply.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandOutcome {
    /// Response to write back to the PTY.
    pub reply: Option<String>,
    /// Cursor movement (columns, rows) after a non-virtual placement.
    pub cursor_advance: Option<(u32, u32)>,
    /// Whether visible graphics might have changed.
    pub changed: bool,
}

/// Viewport run of Unicode placeholder cells referencing one image row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlaceholderRun {
    /// Viewport line.
    pub line: usize,
    /// Viewport column of the first cell.
    pub col: usize,
    /// Number of cells.
    pub len: usize,
    pub image_id: u32,
    /// 0 matches any virtual placement of the image.
    pub placement_id: u32,
    /// Image row encoded by the placeholder diacritics.
    pub image_row: u32,
    /// Image column of the first cell.
    pub image_col: u32,
}

#[derive(Clone, Debug)]
struct Image {
    frame: KittyImageFrame,
    number: u32,
    seq: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Placement {
    image_id: u32,
    placement_id: u32,
    screen: usize,
    /// Absolute line, `GraphicsState::scrolled[screen]` is the top of the active area.
    line: i64,
    col: usize,
    cols: u32,
    rows: u32,
    src_x: u32,
    src_y: u32,
    src_w: u32,
    src_h: u32,
    z_index: i32,
    virtual_placement: bool,
    seq: u64,
}

impl Placement {
    fn contains(&self, line: i64, col: usize) -> bool {
        (self.line..self.line + self.rows as i64).contains(&line)
            && (self.col..self.col + self.cols as usize).contains(&col)
    }
}

/// Summary of a stored image for diagnostics UIs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageSummary {
    pub id: u32,
    pub number: u32,
    pub width: u32,
    pub height: u32,
    pub bytes: usize,
    pub placements: usize,
}

/// Storage for Kitty graphics images and placements of a single terminal.
#[derive(Debug)]
pub struct GraphicsState {
    images: HashMap<u32, Image>,
    placements: Vec<Placement>,
    pending: Option<Command>,
    scrolled: [i64; 2],
    seq: u64,
    revision: u64,
    next_auto_id: u32,
    total_bytes: usize,
    cell_width: u32,
    cell_height: u32,
}

impl Default for GraphicsState {
    fn default() -> Self {
        Self {
            images: HashMap::new(),
            placements: Vec::new(),
            pending: None,
            scrolled: [0; 2],
            seq: 0,
            revision: 0,
            next_auto_id: 0x7f00_0000,
            total_bytes: 0,
            cell_width: 10,
            cell_height: 20,
        }
    }
}

impl GraphicsState {
    /// Update the cell size used to compute placement dimensions.
    pub fn set_cell_size(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.cell_width = width;
            self.cell_height = height;
        }
    }

    /// Cell size in pixels.
    pub fn cell_size(&self) -> (u32, u32) {
        (self.cell_width, self.cell_height)
    }

    /// Total bytes of decoded image data.
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    /// Number of live placements.
    pub fn placement_count(&self) -> usize {
        self.placements.len()
    }

    /// Whether any virtual (Unicode placeholder) placement exists.
    pub fn has_virtual_placements(&self) -> bool {
        self.placements.iter().any(|p| p.virtual_placement)
    }

    /// Summaries of all stored images, sorted by id.
    pub fn image_summaries(&self) -> Vec<ImageSummary> {
        let mut out: Vec<_> = self
            .images
            .values()
            .map(|image| ImageSummary {
                id: image.frame.id,
                number: image.number,
                width: image.frame.width,
                height: image.frame.height,
                bytes: image.frame.rgba.len(),
                placements: self.placements.iter().filter(|p| p.image_id == image.frame.id).count(),
            })
            .collect();
        out.sort_by_key(|summary| summary.id);
        out
    }

    /// Image by id.
    pub fn image(&self, id: u32) -> Option<&KittyImageFrame> {
        self.images.get(&id).map(|image| &image.frame)
    }

    /// Drop all images and placements.
    pub fn reset(&mut self) {
        self.images.clear();
        self.placements.clear();
        self.pending = None;
        self.scrolled = [0; 2];
        self.total_bytes = 0;
    }

    /// Handle a raw graphics command (APC body after `G`).
    pub fn command(&mut self, apc: &[u8], cursor: CursorPosition) -> CommandOutcome {
        let mut cmd = parse_command(apc);

        // Handle chunked transmission.
        if let Some(mut pending) = self.pending.take() {
            pending.payload.extend_from_slice(&cmd.payload);
            if pending.payload.len() > MAX_PAYLOAD_BYTES {
                let reply = reply(&pending, pending.id, "EFBIG:payload too large");
                return CommandOutcome { reply, ..Default::default() };
            }
            if cmd.more {
                self.pending = Some(pending);
                return CommandOutcome::default();
            }
            cmd = pending;
            cmd.more = false;
        } else if cmd.more && matches!(cmd.action, b't' | b'T' | b'q') {
            self.pending = Some(cmd);
            return CommandOutcome::default();
        }

        let wants_reply = cmd.id != 0 || cmd.number != 0;
        let mut outcome = CommandOutcome::default();

        let result = match cmd.action {
            b'q' => self.load(&cmd).map(|_| None),
            b't' | b'T' => self.transmit(&mut cmd).and_then(|id| {
                outcome.changed = true;
                if cmd.action == b'T' { self.place(id, &cmd, cursor).map(Some) } else { Ok(None) }
            }),
            b'p' => match self.resolve_id(&mut cmd) {
                Some(id) => self.place(id, &cmd, cursor).map(Some),
                None => Err("ENOENT:image not found".into()),
            },
            b'd' => {
                self.delete(&cmd, cursor);
                outcome.changed = true;
                return outcome;
            },
            _ => Err("EINVAL:unsupported action".into()),
        };

        match result {
            Ok(placed) => {
                if let Some((cols, rows)) = placed {
                    outcome.changed = true;
                    if !cmd.no_cursor_move && !cmd.virtual_placement {
                        outcome.cursor_advance = Some((cols, rows));
                    }
                }
                if wants_reply {
                    outcome.reply = reply(&cmd, cmd.id, "OK");
                }
            },
            Err(err) => {
                log::debug!("Kitty graphics error: {err}");
                if wants_reply {
                    outcome.reply = reply(&cmd, cmd.id, &err);
                }
            },
        }

        outcome
    }

    /// Track lines scrolled into history (or off the top of the alternate screen).
    pub fn scroll_up(&mut self, screen: usize, lines: usize, history: usize) {
        self.scrolled[screen] += lines as i64;
        if self.placements.is_empty() {
            return;
        }
        let limit = self.scrolled[screen] - history as i64;
        self.placements.retain(|p| {
            p.screen != screen || p.virtual_placement || p.line + p.rows as i64 > limit
        });
    }

    /// Shift on-screen placements down after the top of the screen scrolled down.
    pub fn scroll_down(&mut self, screen: usize, lines: usize, screen_lines: usize) {
        let top = self.scrolled[screen];
        let bottom = top + screen_lines as i64;
        self.placements.retain_mut(|p| {
            if p.screen != screen || p.virtual_placement || p.line < top {
                return true;
            }
            p.line += lines as i64;
            p.line < bottom
        });
    }

    /// Remove placements intersecting the active area of `screen`.
    pub fn clear_visible(&mut self, screen: usize) {
        let top = self.scrolled[screen];
        self.placements.retain(|p| {
            p.screen != screen || p.virtual_placement || p.line + p.rows as i64 <= top
        });
    }

    /// Remove all non-virtual placements on `screen`.
    pub fn reset_screen(&mut self, screen: usize) {
        self.placements.retain(|p| p.screen != screen || p.virtual_placement);
        if screen == 1 {
            self.scrolled[1] = 0;
        }
    }

    /// Compute visible placements for the current viewport.
    pub fn renderable(
        &self,
        screen: usize,
        display_offset: usize,
        lines: usize,
        columns: usize,
        runs: &[PlaceholderRun],
    ) -> RenderableGraphics {
        let mut visible: Vec<(i32, u64, VisibleImagePlacement)> = Vec::new();
        let top = self.scrolled[screen] - display_offset as i64;

        for p in self.placements.iter().filter(|p| !p.virtual_placement && p.screen == screen) {
            let vis = p.line - top;
            let start = vis.max(0);
            let end = (vis + p.rows as i64).min(lines as i64);
            if start >= end || p.col >= columns {
                continue;
            }
            let col_end = (p.col + p.cols as usize).min(columns);
            let skip_rows = (start - vis) as u64;
            let num_rows = (end - start) as u64;
            let num_cols = (col_end - p.col) as u64;

            let src_y = p.src_y + scale(skip_rows, p.src_h, p.rows);
            let src_h = scale(skip_rows + num_rows, p.src_h, p.rows) - scale(skip_rows, p.src_h, p.rows);
            let src_w = scale(num_cols, p.src_w, p.cols);

            visible.push((p.z_index, p.seq, VisibleImagePlacement {
                image_id: p.image_id,
                placement_id: p.placement_id,
                col: p.col,
                line: start as usize,
                cols: num_cols as usize,
                rows: num_rows as usize,
                src_x: p.src_x,
                src_y,
                src_w: src_w.max(1),
                src_h: src_h.max(1),
                z_index: p.z_index,
            }));
        }

        for run in runs {
            let Some(p) = self
                .placements
                .iter()
                .filter(|p| {
                    p.virtual_placement
                        && p.image_id == run.image_id
                        && (run.placement_id == 0 || p.placement_id == run.placement_id)
                })
                .max_by_key(|p| p.seq)
            else {
                continue;
            };
            if run.image_row >= p.rows || run.image_col >= p.cols {
                continue;
            }
            let len = run.len.min((p.cols - run.image_col) as usize).min(columns - run.col);
            if len == 0 {
                continue;
            }
            let (c0, c1) = (run.image_col as u64, run.image_col as u64 + len as u64);
            let (r0, r1) = (run.image_row as u64, run.image_row as u64 + 1);
            let src_x = p.src_x + scale(c0, p.src_w, p.cols);
            let src_y = p.src_y + scale(r0, p.src_h, p.rows);
            let src_w = scale(c1, p.src_w, p.cols) - scale(c0, p.src_w, p.cols);
            let src_h = scale(r1, p.src_h, p.rows) - scale(r0, p.src_h, p.rows);

            visible.push((p.z_index, p.seq, VisibleImagePlacement {
                image_id: p.image_id,
                placement_id: p.placement_id,
                col: run.col,
                line: run.line,
                cols: len,
                rows: 1,
                src_x,
                src_y,
                src_w: src_w.max(1),
                src_h: src_h.max(1),
                z_index: p.z_index,
            }));
        }

        visible.sort_by_key(|(z, seq, _)| (*z, *seq));

        let mut images: Vec<KittyImageFrame> = Vec::new();
        for (_, _, placement) in &visible {
            if !images.iter().any(|image| image.id == placement.image_id) {
                if let Some(image) = self.images.get(&placement.image_id) {
                    images.push(image.frame.clone());
                }
            }
        }

        RenderableGraphics { images, placements: visible.into_iter().map(|(_, _, p)| p).collect() }
    }

    fn alloc_id(&mut self) -> u32 {
        loop {
            self.next_auto_id = self.next_auto_id.wrapping_add(1).max(1);
            if !self.images.contains_key(&self.next_auto_id) {
                return self.next_auto_id;
            }
        }
    }

    fn resolve_id(&self, cmd: &mut Command) -> Option<u32> {
        if cmd.id != 0 {
            return self.images.contains_key(&cmd.id).then_some(cmd.id);
        }
        if cmd.number != 0 {
            let id = self
                .images
                .values()
                .filter(|image| image.number == cmd.number)
                .max_by_key(|image| image.seq)?
                .frame
                .id;
            cmd.id = id;
            return Some(id);
        }
        None
    }

    fn transmit(&mut self, cmd: &mut Command) -> Result<u32, String> {
        let (width, height, rgba) = self.load(cmd)?;
        let id = if cmd.id != 0 { cmd.id } else { self.alloc_id() };
        cmd.id = id;

        self.placements.retain(|p| p.image_id != id);
        if let Some(old) = self.images.remove(&id) {
            self.total_bytes -= old.frame.rgba.len();
        }

        self.revision += 1;
        self.seq += 1;
        self.total_bytes += rgba.len();
        let frame = KittyImageFrame { id, width, height, revision: self.revision, rgba: Arc::new(rgba) };
        self.images.insert(id, Image { frame, number: cmd.number, seq: self.seq });
        self.enforce_quota(id);

        Ok(id)
    }

    fn enforce_quota(&mut self, keep: u32) {
        while self.total_bytes > MAX_TOTAL_BYTES {
            // Prefer evicting unplaced images, oldest first.
            let victim = self
                .images
                .values()
                .filter(|image| image.frame.id != keep)
                .min_by_key(|image| {
                    let placed = self.placements.iter().any(|p| p.image_id == image.frame.id);
                    (placed, image.seq)
                })
                .map(|image| image.frame.id);
            let Some(victim) = victim else { break };
            self.remove_image(victim);
        }
    }

    fn remove_image(&mut self, id: u32) {
        if let Some(image) = self.images.remove(&id) {
            self.total_bytes -= image.frame.rgba.len();
        }
        self.placements.retain(|p| p.image_id != id);
    }

    fn load(&self, cmd: &Command) -> Result<(u32, u32, Vec<u8>), String> {
        let raw: Vec<u8> = cmd.payload.iter().copied().filter(|b| !b.is_ascii_whitespace()).collect();
        let decoded = B64.decode(&raw).map_err(|err| format!("EINVAL:bad base64 data: {err}"))?;

        let mut data = match cmd.medium {
            b'd' => decoded,
            b'f' | b't' => read_file(&decoded, cmd)?,
            _ => return Err("EINVAL:unsupported transmission medium".into()),
        };

        if data.is_empty() {
            return Err("ENODATA:no image data".into());
        }

        if cmd.compression == b'z' {
            data = inflate(&data)?;
        } else if cmd.compression != 0 {
            return Err("EINVAL:unsupported compression".into());
        }

        decode_pixels(cmd, data)
    }

    fn place(&mut self, id: u32, cmd: &Command, cursor: CursorPosition) -> Result<(u32, u32), String> {
        let image = self.images.get_mut(&id).ok_or_else(|| "ENOENT:image not found".to_string())?;
        self.seq += 1;
        image.seq = self.seq;

        let (iw, ih) = (image.frame.width, image.frame.height);
        let src_x = cmd.x.min(iw);
        let src_y = cmd.y.min(ih);
        let src_w = if cmd.w == 0 { iw - src_x } else { cmd.w.min(iw - src_x) };
        let src_h = if cmd.h == 0 { ih - src_y } else { cmd.h.min(ih - src_y) };
        if src_w == 0 || src_h == 0 {
            return Err("EINVAL:empty source rectangle".into());
        }

        let cw = self.cell_width.max(1) as u64;
        let ch = self.cell_height.max(1) as u64;
        let (w, h) = (src_w as u64, src_h as u64);
        let (cols, rows) = match (cmd.cols as u64, cmd.rows as u64) {
            (0, 0) => ((w + cmd.x_offset as u64).div_ceil(cw), (h + cmd.y_offset as u64).div_ceil(ch)),
            (c, 0) => (c, (c * cw * h).div_ceil(w * ch)),
            (0, r) => ((r * ch * w).div_ceil(h * cw), r),
            (c, r) => (c, r),
        };
        let cols = cols.clamp(1, 4096) as u32;
        let rows = rows.clamp(1, 4096) as u32;

        if cmd.placement_id != 0 {
            self.placements.retain(|p| !(p.image_id == id && p.placement_id == cmd.placement_id));
        }
        if self.placements.len() >= MAX_PLACEMENTS {
            self.placements.remove(0);
        }

        self.placements.push(Placement {
            image_id: id,
            placement_id: cmd.placement_id,
            screen: cursor.screen,
            line: self.scrolled[cursor.screen] + cursor.line as i64,
            col: cursor.col,
            cols,
            rows,
            src_x,
            src_y,
            src_w,
            src_h,
            z_index: cmd.z_index,
            virtual_placement: cmd.virtual_placement,
            seq: self.seq,
        });

        Ok((cols, rows))
    }

    fn delete(&mut self, cmd: &Command, cursor: CursorPosition) {
        let free = cmd.delete.is_ascii_uppercase();
        let screen = cursor.screen;
        let top = self.scrolled[screen];
        let cursor_line = top + cursor.line as i64;
        let (x, y) = (cmd.x.saturating_sub(1) as usize, top + cmd.y as i64 - 1);

        let number_id = (cmd.number != 0)
            .then(|| {
                self.images
                    .values()
                    .filter(|image| image.number == cmd.number)
                    .max_by_key(|image| image.seq)
                    .map(|image| image.frame.id)
            })
            .flatten();
        let matches_pid = |p: &Placement| cmd.placement_id == 0 || p.placement_id == cmd.placement_id;
        let on_screen = |p: &Placement| !p.virtual_placement && p.screen == screen;

        let kind = cmd.delete.to_ascii_lowercase();
        let mut affected: Vec<u32> = Vec::new();
        self.placements.retain(|p| {
            let hit = match kind {
                b'a' => p.screen == screen || p.virtual_placement,
                b'i' => p.image_id == cmd.id && matches_pid(p),
                b'n' => Some(p.image_id) == number_id && matches_pid(p),
                b'c' => on_screen(p) && p.contains(cursor_line, cursor.col),
                b'p' => on_screen(p) && p.contains(y, x),
                b'q' => on_screen(p) && p.contains(y, x) && p.z_index == cmd.z_index,
                b'x' => on_screen(p) && (p.col..p.col + p.cols as usize).contains(&x),
                b'y' => on_screen(p) && (p.line..p.line + p.rows as i64).contains(&y),
                b'z' => on_screen(p) && p.z_index == cmd.z_index,
                b'r' => (cmd.x..=cmd.y).contains(&p.image_id),
                _ => false,
            };
            if hit {
                affected.push(p.image_id);
            }
            !hit
        });

        if !free {
            return;
        }

        match kind {
            b'i' => affected.push(cmd.id),
            b'n' => affected.extend(number_id),
            b'r' => affected.extend(self.images.keys().filter(|id| (cmd.x..=cmd.y).contains(*id))),
            _ => (),
        }
        for id in affected {
            if !self.placements.iter().any(|p| p.image_id == id) {
                self.remove_image(id);
            }
        }
    }
}

/// Scale `value` of `total` parts to `size` pixels.
fn scale(value: u64, size: u32, total: u32) -> u32 {
    (value * size as u64 / total.max(1) as u64) as u32
}

fn reply(cmd: &Command, id: u32, msg: &str) -> Option<String> {
    let ok = msg == "OK";
    if (ok && cmd.quiet >= 1) || cmd.quiet >= 2 {
        return None;
    }
    let mut out = format!("\x1b_Gi={id}");
    if cmd.number != 0 {
        let _ = write!(out, ",I={}", cmd.number);
    }
    if cmd.placement_id != 0 {
        let _ = write!(out, ",p={}", cmd.placement_id);
    }
    let _ = write!(out, ";{msg}\x1b\\");
    Some(out)
}

fn read_file(path: &[u8], cmd: &Command) -> Result<Vec<u8>, String> {
    let path = std::str::from_utf8(path).map_err(|_| "EINVAL:invalid file path".to_string())?;
    let io_err = |err: std::io::Error| format!("EBADF:{err}");
    let mut file = File::open(path).map_err(io_err)?;
    if !file.metadata().map_err(io_err)?.is_file() {
        return Err("EINVAL:not a regular file".into());
    }
    if cmd.offset != 0 {
        file.seek(SeekFrom::Start(cmd.offset as u64)).map_err(io_err)?;
    }
    let limit = if cmd.size != 0 { cmd.size as u64 } else { MAX_PAYLOAD_BYTES as u64 };
    let mut data = Vec::new();
    file.take(limit).read_to_end(&mut data).map_err(io_err)?;

    // Temporary files must be removed by the terminal once read.
    if cmd.medium == b't' && path.contains("tty-graphics-protocol") {
        let _ = std::fs::remove_file(path);
    }

    Ok(data)
}

fn inflate(data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(data)
        .take(MAX_IMAGE_BYTES as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|err| format!("EINVAL:zlib decompression failed: {err}"))?;
    Ok(out)
}

fn check_dimensions(width: u32, height: u32) -> Result<(), String> {
    if width == 0 || height == 0 {
        return Err("EINVAL:missing image dimensions".into());
    }
    if width > MAX_DIMENSION
        || height > MAX_DIMENSION
        || width as usize * height as usize * 4 > MAX_IMAGE_BYTES
    {
        return Err("EFBIG:image too large".into());
    }
    Ok(())
}

fn decode_pixels(cmd: &Command, mut data: Vec<u8>) -> Result<(u32, u32, Vec<u8>), String> {
    match cmd.format {
        100 => decode_png(&data),
        24 | 32 => {
            let (width, height) = (cmd.width, cmd.height);
            check_dimensions(width, height)?;
            let bpp = cmd.format as usize / 8;
            let needed = width as usize * height as usize * bpp;
            if data.len() < needed {
                return Err("ENODATA:insufficient image data".into());
            }
            data.truncate(needed);
            let rgba = if bpp == 4 { data } else { rgb_to_rgba(&data) };
            Ok((width, height, rgba))
        },
        _ => Err("EINVAL:unsupported image format".into()),
    }
}

fn rgb_to_rgba(rgb: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgb.len() / 3 * 4);
    for px in rgb.chunks_exact(3) {
        out.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    out
}

fn decode_png(data: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let bad = |err: png::DecodingError| format!("EBADPNG:{err}");
    let limits = png::Limits { bytes: MAX_IMAGE_BYTES };
    let mut decoder = png::Decoder::new_with_limits(std::io::Cursor::new(data), limits);
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(bad)?;
    let (width, height) = (reader.info().width, reader.info().height);
    check_dimensions(width, height)?;

    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).map_err(bad)?;
    buf.truncate(info.buffer_size());

    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => rgb_to_rgba(&buf),
        png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::GrayscaleAlpha => {
            buf.chunks_exact(2).flat_map(|px| [px[0], px[0], px[0], px[1]]).collect()
        },
        png::ColorType::Indexed => return Err("EBADPNG:unexpanded palette".into()),
    };

    if rgba.len() < width as usize * height as usize * 4 {
        return Err("EBADPNG:truncated image".into());
    }

    Ok((width, height, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64(data: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(data)
    }

    fn cursor(line: i32, col: usize) -> CursorPosition {
        CursorPosition { line, col, screen: 0 }
    }

    #[test]
    fn parses_keys_and_payload() {
        let cmd = parse_command(b"a=T,f=100,i=7,p=3,c=4,r=2,z=-5,m=1,q=2,U=1;QUJD");
        assert_eq!(cmd.action, b'T');
        assert_eq!(cmd.format, 100);
        assert_eq!((cmd.id, cmd.placement_id, cmd.cols, cmd.rows), (7, 3, 4, 2));
        assert_eq!(cmd.z_index, -5);
        assert!(cmd.more && cmd.virtual_placement);
        assert_eq!(cmd.quiet, 2);
        assert_eq!(cmd.payload, b"QUJD");

        let cmd = parse_command(b"");
        assert_eq!((cmd.action, cmd.format, cmd.medium), (b't', 32, b'd'));
    }

    #[test]
    fn query_replies_ok_without_storing() {
        let mut state = GraphicsState::default();
        let apc = format!("i=31,s=1,v=1,a=q,t=d,f=24;{}", b64(&[0, 0, 0]));
        let outcome = state.command(apc.as_bytes(), cursor(0, 0));
        assert_eq!(outcome.reply.as_deref(), Some("\x1b_Gi=31;OK\x1b\\"));
        assert!(state.image(31).is_none());

        // Errors are reported too.
        let outcome = state.command(b"i=32,s=1,v=1,a=q,f=24;", cursor(0, 0));
        assert!(outcome.reply.unwrap().starts_with("\x1b_Gi=32;ENODATA"));
    }

    #[test]
    fn quiet_and_anonymous_suppress_replies() {
        let mut state = GraphicsState::default();
        let data = b64(&[1, 2, 3, 4]);
        let outcome = state.command(format!("i=1,s=1,v=1,q=1;{data}").as_bytes(), cursor(0, 0));
        assert_eq!(outcome.reply, None);
        let outcome = state.command(format!("s=1,v=1;{data}").as_bytes(), cursor(0, 0));
        assert_eq!(outcome.reply, None);
        assert_eq!(state.image_summaries().len(), 2);
    }

    #[test]
    fn chunked_rgb_transmission() {
        let mut state = GraphicsState::default();
        let pixels: Vec<u8> = (0..2 * 2 * 3).map(|i| i as u8).collect();
        let encoded = b64(&pixels);
        let (a, b) = encoded.split_at(8);

        let first = format!("a=t,f=24,s=2,v=2,i=5,m=1;{a}");
        assert_eq!(state.command(first.as_bytes(), cursor(0, 0)), CommandOutcome::default());
        let outcome = state.command(format!("m=0;{b}").as_bytes(), cursor(0, 0));
        assert_eq!(outcome.reply.as_deref(), Some("\x1b_Gi=5;OK\x1b\\"));

        let image = state.image(5).unwrap();
        assert_eq!((image.width, image.height), (2, 2));
        assert_eq!(&image.rgba[..8], &[0, 1, 2, 255, 3, 4, 5, 255]);
    }

    #[test]
    fn zlib_rgba_and_png() {
        use std::io::Write;

        let mut state = GraphicsState::default();
        let pixels = [10u8, 20, 30, 40];
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        enc.write_all(&pixels).unwrap();
        let compressed = enc.finish().unwrap();
        let apc = format!("i=2,s=1,v=1,o=z;{}", b64(&compressed));
        assert_eq!(state.command(apc.as_bytes(), cursor(0, 0)).reply.unwrap(), "\x1b_Gi=2;OK\x1b\\");
        assert_eq!(&state.image(2).unwrap().rgba[..], &pixels);

        let mut png_data = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut png_data, 2, 1);
            encoder.set_color(png::ColorType::Rgb);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[255, 0, 0, 0, 255, 0]).unwrap();
        }
        let apc = format!("i=3,f=100;{}", b64(&png_data));
        assert_eq!(state.command(apc.as_bytes(), cursor(0, 0)).reply.unwrap(), "\x1b_Gi=3;OK\x1b\\");
        let image = state.image(3).unwrap();
        assert_eq!((image.width, image.height), (2, 1));
        assert_eq!(&image.rgba[..], &[255, 0, 0, 255, 0, 255, 0, 255]);

        let outcome = state.command(format!("i=4,f=100;{}", b64(b"nope")).as_bytes(), cursor(0, 0));
        assert!(outcome.reply.unwrap().contains("EBADPNG"));
    }

    #[test]
    fn transmit_and_place_computes_cells() {
        let mut state = GraphicsState::default();
        state.set_cell_size(10, 20);
        let pixels = vec![255u8; 25 * 30 * 4];
        let apc = format!("a=T,i=9,p=1,s=25,v=30;{}", b64(&pixels));
        let outcome = state.command(apc.as_bytes(), cursor(2, 3));
        assert_eq!(outcome.reply.as_deref(), Some("\x1b_Gi=9,p=1;OK\x1b\\"));
        assert_eq!(outcome.cursor_advance, Some((3, 2)));

        let graphics = state.renderable(0, 0, 10, 80, &[]);
        assert_eq!(graphics.images.len(), 1);
        assert_eq!(graphics.placements, vec![VisibleImagePlacement {
            image_id: 9,
            placement_id: 1,
            col: 3,
            line: 2,
            cols: 3,
            rows: 2,
            src_x: 0,
            src_y: 0,
            src_w: 25,
            src_h: 30,
            z_index: 0,
        }]);

        // Re-placing with the same placement id replaces it.
        let outcome = state.command(b"a=p,i=9,p=1,c=6,C=1", cursor(0, 0));
        assert_eq!(outcome.cursor_advance, None);
        let graphics = state.renderable(0, 0, 10, 80, &[]);
        assert_eq!(graphics.placements.len(), 1);
        assert_eq!((graphics.placements[0].cols, graphics.placements[0].rows), (6, 4));

        // Unknown image.
        let outcome = state.command(b"a=p,i=99", cursor(0, 0));
        assert!(outcome.reply.unwrap().contains("ENOENT"));
    }

    #[test]
    fn scrolling_clips_placements() {
        let mut state = GraphicsState::default();
        state.set_cell_size(10, 10);
        let pixels = vec![0u8; 10 * 40 * 4];
        state.command(format!("a=T,i=1,s=10,v=40,q=2;{}", b64(&pixels)).as_bytes(), cursor(0, 0));

        state.scroll_up(0, 2, 100);
        let graphics = state.renderable(0, 0, 10, 80, &[]);
        let p = graphics.placements[0];
        assert_eq!((p.line, p.rows, p.src_y, p.src_h), (0, 2, 20, 20));

        // Visible again when scrolled back into history.
        let graphics = state.renderable(0, 2, 10, 80, &[]);
        assert_eq!(graphics.placements[0].rows, 4);

        // Dropped once it leaves the history.
        state.scroll_up(0, 10, 5);
        assert_eq!(state.placement_count(), 0);
    }

    #[test]
    fn delete_variants() {
        let mut state = GraphicsState::default();
        state.set_cell_size(10, 10);
        let pixels = b64(&[0u8; 4]);
        state.command(format!("a=T,i=1,s=1,v=1,q=2;{pixels}").as_bytes(), cursor(0, 0));
        state.command(format!("a=T,i=2,s=1,v=1,q=2,z=5;{pixels}").as_bytes(), cursor(3, 3));
        assert_eq!(state.placement_count(), 2);

        state.command(b"a=d,d=z,z=5", cursor(0, 0));
        assert_eq!(state.placement_count(), 1);
        assert!(state.image(2).is_some());

        state.command(b"a=d,d=p,x=1,y=1", cursor(5, 5));
        assert_eq!(state.placement_count(), 0);

        state.command(b"a=p,i=1", cursor(0, 0));
        state.command(b"a=d,d=I,i=1", cursor(0, 0));
        assert!(state.image(1).is_none());

        state.command(b"a=d,d=A", cursor(0, 0));
        assert!(state.image(2).is_some());
        state.command(b"a=d,d=R,x=1,y=10", cursor(0, 0));
        assert!(state.image_summaries().is_empty());
    }

    #[test]
    fn image_numbers_get_ids() {
        let mut state = GraphicsState::default();
        let outcome = state.command(format!("I=13,s=1,v=1;{}", b64(&[0; 4])).as_bytes(), cursor(0, 0));
        let reply = outcome.reply.unwrap();
        assert!(reply.contains(",I=13;OK"), "{reply}");
        let outcome = state.command(b"a=p,I=13", cursor(0, 0));
        assert!(outcome.reply.unwrap().contains(",I=13;OK"));
    }

    #[test]
    fn virtual_placements_resolve_runs() {
        let mut state = GraphicsState::default();
        let pixels = vec![0u8; 40 * 20 * 4];
        state.command(format!("a=T,U=1,i=42,c=4,r=2,s=40,v=20,q=2;{}", b64(&pixels)).as_bytes(), cursor(0, 0));
        assert!(state.has_virtual_placements());
        assert!(state.renderable(0, 0, 10, 80, &[]).is_empty());

        let run = PlaceholderRun {
            line: 5,
            col: 10,
            len: 4,
            image_id: 42,
            placement_id: 0,
            image_row: 1,
            image_col: 0,
        };
        let graphics = state.renderable(0, 0, 10, 80, &[run]);
        let p = graphics.placements[0];
        assert_eq!((p.line, p.col, p.cols, p.rows), (5, 10, 4, 1));
        assert_eq!((p.src_x, p.src_y, p.src_w, p.src_h), (0, 10, 40, 10));
    }

    #[test]
    fn alt_screen_reset_keeps_primary() {
        let mut state = GraphicsState::default();
        let pixels = b64(&[0u8; 4]);
        state.command(format!("a=T,i=1,s=1,v=1,q=2;{pixels}").as_bytes(), cursor(0, 0));
        let alt = CursorPosition { line: 0, col: 0, screen: 1 };
        state.command(b"a=p,i=1,p=2", alt);
        assert_eq!(state.placement_count(), 2);
        state.reset_screen(1);
        assert_eq!(state.placement_count(), 1);
        state.clear_visible(0);
        assert_eq!(state.placement_count(), 0);
    }
}
