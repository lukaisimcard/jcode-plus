//! Streaming interceptor for sequences `vte` drops.
//!
//! `vte::ansi::Processor` ignores APC strings and unknown OSC numbers. This scanner sits in
//! front of it, picks out Kitty graphics APCs (`ESC _ G ... ESC \`), notification OSCs
//! (`OSC 9`, `OSC 99`, `OSC 777;notify`) and the cell size query (`CSI 16 t`), and passes
//! everything else through unchanged. Partial sequences are buffered across PTY reads and
//! segments are emitted in stream order, so graphics commands apply at the right cursor
//! position relative to the surrounding text.

use std::collections::HashMap;
use std::mem;

use base64::Engine;

/// Maximum buffered size of a single APC/OSC string.
const MAX_STRING_BYTES: usize = 64 << 20;

/// Maximum size of a notification title or body.
const MAX_NOTIFICATION_BYTES: usize = 16 << 10;

/// Maximum number of in-flight multi-part OSC 99 notifications.
const MAX_PENDING_NOTIFICATIONS: usize = 32;

/// Default notification title when none is supplied.
pub const DEFAULT_TITLE: &str = "jcode+";

/// Piece of PTY output, in stream order.
#[derive(Debug, PartialEq, Eq)]
pub enum Segment<'a> {
    /// Bytes for the regular VTE parser.
    Text(&'a [u8]),
    /// Kitty graphics APC body, without the leading `G`.
    KittyGraphics(Vec<u8>),
    /// Desktop notification.
    Notification { title: String, body: String, urgency: u8 },
    /// `CSI 16 t`: report the cell size in pixels.
    CellSizeQuery,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum State {
    #[default]
    Ground,
    Escape,
    /// Matching `CSI 16 t`, value is the number of matched bytes after `CSI`.
    Csi(usize),
    /// Reading the OSC number.
    OscNumber,
    /// Inside an intercepted string (APC or OSC).
    String { esc: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StringKind {
    Apc,
    Osc(u16),
}

#[derive(Clone, Debug, Default)]
struct PendingNotification {
    title: String,
    body: String,
    urgency: u8,
}

/// Stateful scanner splitting PTY output into [`Segment`]s.
#[derive(Debug, Default)]
pub struct Interceptor {
    state: State,
    kind: Option<StringKind>,
    prefix: Vec<u8>,
    buf: Vec<u8>,
    overflow: bool,
    pending: HashMap<String, PendingNotification>,
}

impl Interceptor {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a sequence is partially buffered.
    pub fn is_ground(&self) -> bool {
        self.state == State::Ground
    }

    /// Scan `input`, calling `out` for every segment in order.
    pub fn feed<F: FnMut(Segment<'_>)>(&mut self, input: &[u8], mut out: F) {
        // Start of text not yet emitted.
        let mut start = 0;
        let mut i = 0;

        while i < input.len() {
            let byte = input[i];
            match self.state {
                State::Ground => match input[i..].iter().position(|&b| b == 0x1b) {
                    Some(offset) => {
                        let esc = i + offset;
                        if esc > start {
                            out(Segment::Text(&input[start..esc]));
                        }
                        self.state = State::Escape;
                        i = esc + 1;
                        start = i;
                        continue;
                    },
                    None => {
                        i = input.len();
                        continue;
                    },
                },
                State::Escape => match byte {
                    b'_' => self.begin_string(StringKind::Apc),
                    b']' => {
                        self.prefix.clear();
                        self.state = State::OscNumber;
                    },
                    b'[' => self.state = State::Csi(0),
                    _ => {
                        // Not ours, hand the escape back and reprocess this byte.
                        out(Segment::Text(b"\x1b"));
                        self.state = State::Ground;
                        start = i;
                        continue;
                    },
                },
                State::Csi(matched) => {
                    const QUERY: &[u8] = b"16t";
                    if byte == QUERY[matched] {
                        if matched + 1 == QUERY.len() {
                            out(Segment::CellSizeQuery);
                            self.state = State::Ground;
                        } else {
                            self.state = State::Csi(matched + 1);
                        }
                    } else {
                        let mut text = vec![0x1b, b'['];
                        text.extend_from_slice(&QUERY[..matched]);
                        out(Segment::Text(&text));
                        self.state = State::Ground;
                        start = i;
                        continue;
                    }
                },
                State::OscNumber => {
                    if byte.is_ascii_digit() && self.prefix.len() < 3 {
                        self.prefix.push(byte);
                    } else {
                        let num = match (byte, self.prefix.as_slice()) {
                            (b';', b"9") => Some(9),
                            (b';', b"99") => Some(99),
                            (b';', b"777") => Some(777),
                            _ => None,
                        };
                        match num {
                            Some(num) => self.begin_string(StringKind::Osc(num)),
                            None => {
                                let mut text = vec![0x1b, b']'];
                                text.append(&mut self.prefix);
                                out(Segment::Text(&text));
                                self.state = State::Ground;
                                start = i;
                                continue;
                            },
                        }
                    }
                },
                State::String { esc: true } => {
                    if byte == b'\\' {
                        self.finish_string(&mut out);
                    } else {
                        // ESC aborts the string, then starts a new sequence.
                        self.abort_string();
                        self.state = State::Escape;
                        start = i;
                        continue;
                    }
                },
                State::String { esc: false } => {
                    // Fast path: copy everything up to the next control byte.
                    let end = input[i..]
                        .iter()
                        .position(|&b| matches!(b, 0x1b | 0x07 | 0x18 | 0x1a))
                        .map_or(input.len(), |offset| i + offset);
                    self.push_string(&input[i..end]);
                    i = end;
                    if let Some(&control) = input.get(end) {
                        match control {
                            0x1b => self.state = State::String { esc: true },
                            0x07 => self.finish_string(&mut out),
                            // CAN and SUB cancel the sequence.
                            _ => self.abort_string(),
                        }
                        i += 1;
                    }
                    start = i;
                    continue;
                },
            }

            i += 1;
            start = i;
        }

        if self.state == State::Ground && start < input.len() {
            out(Segment::Text(&input[start..]));
        }
    }

    fn begin_string(&mut self, kind: StringKind) {
        self.kind = Some(kind);
        self.buf.clear();
        self.overflow = false;
        self.state = State::String { esc: false };
    }

    fn push_string(&mut self, bytes: &[u8]) {
        if self.overflow || self.buf.len() + bytes.len() > MAX_STRING_BYTES {
            self.overflow = true;
            self.buf = Vec::new();
        } else {
            self.buf.extend_from_slice(bytes);
        }
    }

    fn abort_string(&mut self) {
        self.buf.clear();
        self.kind = None;
        self.state = State::Ground;
    }

    fn finish_string<F: FnMut(Segment<'_>)>(&mut self, out: &mut F) {
        self.state = State::Ground;
        let kind = self.kind.take();
        let data = mem::take(&mut self.buf);
        if mem::take(&mut self.overflow) {
            log::warn!("Dropping oversized escape sequence");
            return;
        }

        match kind {
            Some(StringKind::Apc) => {
                if data.first() == Some(&b'G') {
                    let mut data = data;
                    data.remove(0);
                    out(Segment::KittyGraphics(data));
                }
            },
            Some(StringKind::Osc(num)) => {
                if let Some((title, body, urgency)) = self.parse_notification(num, &data) {
                    out(Segment::Notification { title, body, urgency });
                }
            },
            None => (),
        }
    }

    fn parse_notification(&mut self, num: u16, data: &[u8]) -> Option<(String, String, u8)> {
        let text = String::from_utf8_lossy(data);
        match num {
            9 => parse_osc9(&text),
            777 => parse_osc777(&text),
            _ => self.parse_osc99(&text),
        }
    }

    /// Kitty desktop notifications: `OSC 99 ; metadata ; payload ST`.
    fn parse_osc99(&mut self, text: &str) -> Option<(String, String, u8)> {
        let (meta, payload) = text.split_once(';').unwrap_or(("", text));

        let mut id = String::new();
        let mut done = true;
        let mut part = "title";
        let mut urgency = None;
        let mut base64 = false;
        for kv in meta.split(':') {
            let Some((key, value)) = kv.split_once('=') else { continue };
            match key {
                "i" => id = value.chars().take(64).collect(),
                "d" => done = value != "0",
                "p" => part = value,
                "u" => urgency = value.parse::<u8>().ok().map(|u| u.min(2)),
                "e" => base64 = value == "1",
                _ => (),
            }
        }

        // Queries and non-text payloads (icons, buttons, ...) are not supported.
        if !matches!(part, "title" | "body") {
            return None;
        }

        let payload = if base64 {
            let bytes = base64::engine::general_purpose::STANDARD.decode(payload.trim()).ok()?;
            String::from_utf8_lossy(&bytes).into_owned()
        } else {
            payload.to_owned()
        };

        if self.pending.len() >= MAX_PENDING_NOTIFICATIONS && !self.pending.contains_key(&id) {
            self.pending.clear();
        }
        let entry = self.pending.entry(id.clone()).or_insert_with(|| PendingNotification {
            urgency: 1,
            ..Default::default()
        });
        if let Some(urgency) = urgency {
            entry.urgency = urgency;
        }
        let target = if part == "body" { &mut entry.body } else { &mut entry.title };
        push_limited(target, &payload);

        if !done {
            return None;
        }

        let done = self.pending.remove(&id)?;
        let (title, body) = match (done.title.is_empty(), done.body.is_empty()) {
            (true, true) => return None,
            (true, false) => (DEFAULT_TITLE.to_owned(), done.body),
            _ => (done.title, done.body),
        };
        Some((sanitize(&title), sanitize(&body), done.urgency))
    }
}

/// iTerm2 style `OSC 9 ; message ST`.
fn parse_osc9(text: &str) -> Option<(String, String, u8)> {
    // ConEmu uses `OSC 9 ; <number> ; ...` for progress and other non-notification commands.
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 && matches!(text.as_bytes().get(digits), None | Some(b';')) {
        return None;
    }

    let body = sanitize(text);
    (!body.is_empty()).then(|| (DEFAULT_TITLE.to_owned(), body, 1))
}

/// urxvt/VTE style `OSC 777 ; notify ; title ; body ST`.
fn parse_osc777(text: &str) -> Option<(String, String, u8)> {
    let rest = text.strip_prefix("notify;")?;
    let (title, body) = rest.split_once(';').unwrap_or((rest, ""));
    let title = if title.is_empty() { DEFAULT_TITLE.to_owned() } else { sanitize(title) };
    Some((title, sanitize(body), 1))
}

fn push_limited(target: &mut String, text: &str) {
    for c in text.chars() {
        if target.len() + c.len_utf8() > MAX_NOTIFICATION_BYTES {
            break;
        }
        target.push(c);
    }
}

/// Strip control characters and cap the length.
fn sanitize(text: &str) -> String {
    let mut out = String::new();
    let filtered: String = text.chars().filter(|c| !c.is_control() || *c == '\n').collect();
    push_limited(&mut out, filtered.trim());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    enum Owned {
        Text(Vec<u8>),
        Kitty(Vec<u8>),
        Notify(String, String, u8),
        CellSize,
    }

    fn run(interceptor: &mut Interceptor, chunks: &[&[u8]]) -> Vec<Owned> {
        let mut out: Vec<Owned> = Vec::new();
        for chunk in chunks {
            interceptor.feed(chunk, |segment| match segment {
                Segment::Text(text) => match out.last_mut() {
                    Some(Owned::Text(prev)) => prev.extend_from_slice(text),
                    _ => out.push(Owned::Text(text.to_vec())),
                },
                Segment::KittyGraphics(apc) => out.push(Owned::Kitty(apc)),
                Segment::Notification { title, body, urgency } => {
                    out.push(Owned::Notify(title, body, urgency))
                },
                Segment::CellSizeQuery => out.push(Owned::CellSize),
            });
        }
        out
    }

    fn text(t: &[u8]) -> Owned {
        Owned::Text(t.to_vec())
    }

    #[test]
    fn plain_text_and_other_escapes_pass_through() {
        let mut it = Interceptor::new();
        let input: &[u8] = b"a\x1b[31mb\x1b]0;title\x07c\x1b[1;16t\x1b[?2026h\x1bPdcs\x1b\\\x1b]52;c;?\x07";
        assert_eq!(run(&mut it, &[input]), vec![text(input)]);

        // Split at every byte.
        let mut it = Interceptor::new();
        let chunks: Vec<&[u8]> = input.chunks(1).collect();
        assert_eq!(run(&mut it, &chunks), vec![text(input)]);
        assert!(it.is_ground());
    }

    #[test]
    fn kitty_apc_is_extracted_in_order() {
        let mut it = Interceptor::new();
        let out = run(&mut it, &[b"hello \x1b_Gi=1,", b"a=q;AAAA\x1b", b"\\ world"]);
        assert_eq!(out, vec![
            text(b"hello "),
            Owned::Kitty(b"i=1,a=q;AAAA".to_vec()),
            text(b" world"),
        ]);

        // Non-graphics APC strings are swallowed, like vte does.
        let mut it = Interceptor::new();
        assert_eq!(run(&mut it, &[b"x\x1b_other\x1b\\y"]), vec![text(b"xy")]);
    }

    #[test]
    fn byte_by_byte_apc() {
        let input = b"\x1b_Ga=T,f=100;QUJD\x1b\\done";
        let mut it = Interceptor::new();
        let chunks: Vec<&[u8]> = input.chunks(1).collect();
        assert_eq!(run(&mut it, &chunks), vec![
            Owned::Kitty(b"a=T,f=100;QUJD".to_vec()),
            text(b"done"),
        ]);
    }

    #[test]
    fn aborted_strings() {
        let mut it = Interceptor::new();
        // ESC inside the string aborts it and starts a new escape.
        let out = run(&mut it, &[b"\x1b_Gabc\x1b[1mX"]);
        assert_eq!(out, vec![text(b"\x1b[1mX")]);
        // CAN cancels.
        let out = run(&mut it, &[b"\x1b]9;hi\x18ok"]);
        assert_eq!(out, vec![text(b"ok")]);
    }

    #[test]
    fn cell_size_query() {
        let mut it = Interceptor::new();
        let out = run(&mut it, &[b"a\x1b[1", b"6tb\x1b[14t\x1b[161t"]);
        assert_eq!(out, vec![text(b"a"), Owned::CellSize, text(b"b\x1b[14t\x1b[161t")]);
    }

    #[test]
    fn osc9_notifications() {
        let mut it = Interceptor::new();
        let out = run(&mut it, &[b"\x1b]9;Build complete\x07\x1b]9;4;1;50\x07\x1b]9;\x1b\\"]);
        assert_eq!(out, vec![Owned::Notify(DEFAULT_TITLE.into(), "Build complete".into(), 1)]);

        // Text starting with digits is still a notification.
        let out = run(&mut it, &[b"\x1b]9;3 tests failed\x1b\\"]);
        assert_eq!(out, vec![Owned::Notify(DEFAULT_TITLE.into(), "3 tests failed".into(), 1)]);
    }

    #[test]
    fn osc99_notifications() {
        let mut it = Interceptor::new();
        let out = run(&mut it, &[
            b"\x1b]99;i=job1:d=0:u=2;jcode alert\x1b\\",
            b"\x1b]99;i=job1:d=1:p=body;Approval needed\x1b\\",
        ]);
        assert_eq!(out, vec![Owned::Notify("jcode alert".into(), "Approval needed".into(), 2)]);

        let out = run(&mut it, &[b"\x1b]99;;Simple\x1b\\"]);
        assert_eq!(out, vec![Owned::Notify("Simple".into(), String::new(), 1)]);

        let out = run(&mut it, &[b"\x1b]99;e=1:p=body;aGVsbG8=\x1b\\"]);
        assert_eq!(out, vec![Owned::Notify(DEFAULT_TITLE.into(), "hello".into(), 1)]);

        // Queries are ignored.
        assert!(run(&mut it, &[b"\x1b]99;i=x:p=?;\x1b\\"]).is_empty());
    }

    #[test]
    fn osc777_notifications() {
        let mut it = Interceptor::new();
        let out = run(&mut it, &[b"\x1b]777;notify;Done;All \x01good\x07\x1b]777;other\x07"]);
        assert_eq!(out, vec![Owned::Notify("Done".into(), "All good".into(), 1)]);
    }
}
