//! End-to-end tests: PTY bytes -> interceptor -> VTE / Term graphics.

use std::cell::RefCell;
use std::rc::Rc;

use base64::Engine;

use crate::event::{Event, EventListener};
use crate::graphics::interceptor::{Interceptor, Segment};
use crate::graphics::placeholder::{PLACEHOLDER, diacritic_for};
use crate::index::{Column, Line};
use crate::term::test::TermSize;
use crate::term::{Config, Term};
use crate::vte::ansi;

#[derive(Clone, Default)]
struct Events(Rc<RefCell<Vec<Event>>>);

impl EventListener for Events {
    fn send_event(&self, event: Event) {
        self.0.borrow_mut().push(event);
    }
}

/// Minimal copy of the event loop's dispatching.
struct Harness {
    term: Term<Events>,
    events: Events,
    parser: ansi::Processor,
    interceptor: Interceptor,
    replies: Vec<String>,
}

impl Harness {
    fn new(columns: usize, lines: usize) -> Self {
        let events = Events::default();
        let mut term = Term::new(Config::default(), &TermSize::new(columns, lines), events.clone());
        term.set_cell_pixel_size(10, 20);
        Self { term, events, parser: ansi::Processor::new(), interceptor: Interceptor::new(), replies: Vec::new() }
    }

    fn feed(&mut self, bytes: &[u8]) {
        let Self { term, events, parser, interceptor, replies } = self;
        interceptor.feed(bytes, |segment| match segment {
            Segment::Text(text) => parser.advance(term, text),
            Segment::KittyGraphics(apc) => {
                crate::event_loop::settle_sync(parser, term);
                replies.extend(term.handle_kitty_graphics(&apc).reply)
            },
            Segment::Notification { title, body, urgency } => {
                events.send_event(Event::Notification { title, body, urgency })
            },
            Segment::CellSizeQuery => {
                let (w, h) = term.cell_pixel_size();
                replies.push(format!("\x1b[6;{h};{w}t"));
            },
        });
    }
}

fn rgba_apc(keys: &str, width: u32, height: u32) -> Vec<u8> {
    let pixels = vec![0x80u8; (width * height * 4) as usize];
    let data = base64::engine::general_purpose::STANDARD.encode(pixels);
    format!("\x1b_G{keys},s={width},v={height};{data}\x1b\\").into_bytes()
}

#[test]
fn query_reply_and_cell_size() {
    let mut h = Harness::new(20, 5);
    h.feed(b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[16t");
    assert_eq!(h.replies, vec!["\x1b_Gi=31;OK\x1b\\".to_owned(), "\x1b[6;20;10t".to_owned()]);
}

#[test]
fn placement_uses_cursor_and_moves_it() {
    let mut h = Harness::new(20, 10);
    // 25x30 px with 10x20 px cells => 3 cols x 2 rows.
    let mut bytes = b"ab".to_vec();
    bytes.extend(rgba_apc("a=T,i=1,q=2", 25, 30));
    bytes.extend_from_slice(b"Z");
    // Split everywhere to exercise chunk boundaries.
    for chunk in bytes.chunks(7) {
        h.feed(chunk);
    }

    let graphics = h.term.renderable_graphics();
    assert_eq!(graphics.images.len(), 1);
    let p = graphics.placements[0];
    assert_eq!((p.line, p.col, p.cols, p.rows), (0, 2, 3, 2));

    // Cursor ends after the bottom-right cell; text continues there.
    assert_eq!(h.term.grid()[Line(1)][Column(5)].c, 'Z');
    assert_eq!(h.term.grid()[Line(0)][Column(0)].c, 'a');
}

#[test]
fn placement_inside_synchronized_update_uses_buffered_cursor() {
    let mut h = Harness::new(20, 10);
    // jcode wraps every frame in DEC 2026; the image must land after the buffered text.
    let mut bytes = b"\x1b[?2026hab".to_vec();
    bytes.extend(rgba_apc("a=T,i=1,q=2", 25, 30));
    bytes.extend_from_slice(b"Z\x1b[?2026l");
    for chunk in bytes.chunks(5) {
        h.feed(chunk);
    }

    let graphics = h.term.renderable_graphics();
    assert_eq!(graphics.placements.len(), 1);
    let p = graphics.placements[0];
    assert_eq!((p.line, p.col, p.cols, p.rows), (0, 2, 3, 2));
    assert_eq!(h.term.grid()[Line(0)][Column(0)].c, 'a');
    assert_eq!(h.term.grid()[Line(1)][Column(5)].c, 'Z');
    // The rest of the frame is still synchronized until ESU arrives.
    assert_eq!(h.parser.sync_bytes_count(), 0);
}

#[test]
fn sync_stays_active_after_out_of_band_graphics() {
    let mut h = Harness::new(20, 10);
    let mut bytes = b"\x1b[?2026hab".to_vec();
    bytes.extend(rgba_apc("a=T,i=1,q=2", 10, 20));
    bytes.extend_from_slice(b"cd");
    h.feed(&bytes);
    // Text after the image is buffered again (frame not yet complete).
    assert!(h.parser.sync_timeout().sync_timeout().is_some());
    assert_eq!(h.term.grid()[Line(0)][Column(3)].c, ' ');
    h.feed(b"\x1b[?2026l");
    assert_eq!(h.term.grid()[Line(0)][Column(3)].c, 'c');
}

#[test]
fn placements_scroll_and_clear() {
    let mut h = Harness::new(20, 4);
    h.feed(&rgba_apc("a=T,i=1,q=2,C=1", 10, 20));
    h.feed(b"\r\n\r\n\r\n\r\n");

    // Scrolled one line into history.
    assert!(h.term.renderable_graphics().is_empty());
    h.term.scroll_display(crate::grid::Scroll::Delta(1));
    assert_eq!(h.term.renderable_graphics().placements[0].line, 0);
    h.term.scroll_display(crate::grid::Scroll::Bottom);

    // Clearing the screen removes visible placements.
    h.feed(b"\x1b[H");
    h.feed(&rgba_apc("a=T,i=2,q=2,C=1", 10, 20));
    assert_eq!(h.term.renderable_graphics().placements.len(), 1);
    h.feed(b"\x1b[2J");
    assert!(h.term.renderable_graphics().is_empty());

    // Full reset drops everything.
    h.feed(b"\x1bc");
    assert!(h.term.graphics().image_summaries().is_empty());
}

#[test]
fn alt_screen_images_are_discarded() {
    let mut h = Harness::new(20, 4);
    h.feed(&rgba_apc("a=T,i=1,q=2,C=1", 10, 20));
    h.feed(b"\x1b[?1049h");
    assert!(h.term.renderable_graphics().is_empty());
    h.feed(&rgba_apc("a=T,i=2,q=2,C=1", 10, 20));
    assert_eq!(h.term.renderable_graphics().placements[0].image_id, 2);
    h.feed(b"\x1b[?1049l");
    let graphics = h.term.renderable_graphics();
    assert_eq!(graphics.placements.len(), 1);
    assert_eq!(graphics.placements[0].image_id, 1);
}

#[test]
fn unicode_placeholders_render_virtual_placement() {
    let mut h = Harness::new(20, 5);
    // Image id 42 => fg color 38;5;42, 2x2 cells.
    h.feed(&rgba_apc("a=T,U=1,i=42,c=2,r=2,q=2", 20, 40));
    assert!(h.term.renderable_graphics().is_empty());

    let mut text = String::from("\x1b[2;4H\x1b[38;5;42m");
    for row in 0..2 {
        if row == 1 {
            text.push_str("\x1b[3;4H");
        }
        // First cell carries row+col diacritics, the second inherits.
        text.push(PLACEHOLDER);
        text.push(diacritic_for(row).unwrap());
        text.push(diacritic_for(0).unwrap());
        text.push(PLACEHOLDER);
        text.push(diacritic_for(row).unwrap());
    }
    text.push_str("\x1b[39m");
    h.feed(text.as_bytes());

    let graphics = h.term.renderable_graphics();
    assert_eq!(graphics.images.len(), 1);
    assert_eq!(graphics.placements.len(), 2);
    for (row, p) in graphics.placements.iter().enumerate() {
        assert_eq!((p.image_id, p.line, p.col, p.cols, p.rows), (42, 1 + row, 3, 2, 1));
        assert_eq!((p.src_x, p.src_y, p.src_w, p.src_h), (0, row as u32 * 20, 20, 20));
    }
}

#[test]
fn placeholder_high_id_byte_is_inherited() {
    let mut h = Harness::new(20, 5);
    // id 0x4A000001: low 24 bits in the truecolor fg, high byte as the third diacritic.
    let id: u32 = 0x4A00_0001;
    h.feed(&rgba_apc(&format!("a=T,U=1,i={id},c=3,r=1,q=2"), 30, 20));

    // Like ratatui-image: only the first cell carries diacritics, the rest are bare.
    let mut text = String::from("\x1b[38;2;0;0;1m");
    text.push(PLACEHOLDER);
    text.push(diacritic_for(0).unwrap());
    text.push(diacritic_for(0).unwrap());
    text.push(diacritic_for(0x4A).unwrap());
    text.push(PLACEHOLDER);
    text.push(PLACEHOLDER);
    text.push_str("\x1b[39m");
    h.feed(text.as_bytes());

    let graphics = h.term.renderable_graphics();
    assert_eq!(graphics.placements.len(), 1);
    let p = graphics.placements[0];
    assert_eq!((p.image_id, p.line, p.col, p.cols, p.rows), (id, 0, 0, 3, 1));
}

#[test]
fn notifications_become_events() {
    let mut h = Harness::new(20, 5);
    h.feed(b"x\x1b]9;Agent finished\x07y\x1b]99;i=1:d=0;Approval\x1b\\\x1b]99;i=1:p=body;run tests?\x1b\\");
    let events = h.events.0.borrow();
    let notifications: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            Event::Notification { title, body, urgency } => Some((title.clone(), body.clone(), *urgency)),
            _ => None,
        })
        .collect();
    assert_eq!(notifications, vec![
        ("jcode+".to_owned(), "Agent finished".to_owned(), 1),
        ("Approval".to_owned(), "run tests?".to_owned(), 1),
    ]);
    assert_eq!(h.term.grid()[Line(0)][Column(1)].c, 'y');
}
