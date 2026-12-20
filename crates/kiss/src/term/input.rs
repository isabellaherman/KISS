//! Terminal input parser: raw bytes -> keys, mouse, paste and terminal replies.
//!
//! Hand-rolled on purpose: it must also understand the replies to our capability
//! queries (kitty graphics, DA1, cell size, XTVERSION), which general-purpose
//! input crates swallow.

pub use kiss_proto::{Button, Key, Mods};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseKind {
    Down(Button),
    Up(Button),
    Drag(Button),
    Move,
    ScrollUp,
    ScrollDown,
    ScrollLeft,
    ScrollRight,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// Answer to the kitty graphics query; `true` when the terminal said OK.
    KittyGraphics(bool),
    /// Primary device attributes; `sixel` when attribute 4 is listed.
    Da1 { sixel: bool },
    /// Cell size in pixels (`CSI 6 ; h ; w t`).
    CellSize { w: u16, h: u16 },
    /// Text area size in pixels (`CSI 4 ; h ; w t`).
    TextAreaPx { w: u32, h: u32 },
    /// Terminal name and version (XTVERSION).
    XtVersion(String),
    /// iTerm2's own report of its cell size, already in device pixels
    /// (`OSC 1337 ; ReportCellSize = height ; width ; scale`, in points).
    ItermCell { w: u16, h: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Key(Key, Mods),
    /// Zero-based cell coordinates.
    Mouse { kind: MouseKind, col: u16, row: u16, mods: Mods },
    Paste(String),
    Reply(Reply),
}

const ESC: u8 = 0x1b;
const PASTE_END: &[u8] = b"\x1b[201~";

#[derive(Default)]
pub struct Parser {
    buf: Vec<u8>,
    in_paste: bool,
}

enum Step {
    /// Consumed `n` bytes and maybe produced an event.
    Done(usize, Option<Event>),
    /// Sequence is incomplete: wait for more bytes.
    NeedMore,
}

impl Parser {
    pub fn new() -> Self {
        Self::default()
    }

    /// True when bytes are buffered waiting for the rest of a sequence
    /// (typically a lone ESC, which may be the Escape key).
    pub fn pending(&self) -> bool {
        !self.buf.is_empty()
    }

    pub fn feed(&mut self, bytes: &[u8], out: &mut Vec<Event>) {
        self.buf.extend_from_slice(bytes);
        self.drain(out, false);
    }

    /// Called after a short timeout with no new bytes: resolve ambiguity.
    pub fn flush(&mut self, out: &mut Vec<Event>) {
        self.drain(out, true);
    }

    fn drain(&mut self, out: &mut Vec<Event>, timed_out: bool) {
        let mut pos = 0;
        while pos < self.buf.len() {
            let rest = &self.buf[pos..];
            if self.in_paste {
                match find(rest, PASTE_END) {
                    Some(end) => {
                        out.push(Event::Paste(String::from_utf8_lossy(&rest[..end]).into_owned()));
                        pos += end + PASTE_END.len();
                        self.in_paste = false;
                    }
                    None => break,
                }
                continue;
            }
            match parse_one(rest, timed_out) {
                Step::Done(n, ev) => {
                    pos += n;
                    match ev {
                        Some(Event::Paste(_)) => self.in_paste = true,
                        Some(ev) => out.push(ev),
                        None => {}
                    }
                }
                Step::NeedMore => break,
            }
        }
        self.buf.drain(..pos);
        // Never let a broken sequence grow without bound.
        if !self.in_paste && self.buf.len() > 4096 {
            self.buf.clear();
        }
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn key(k: Key, m: Mods) -> Option<Event> {
    Some(Event::Key(k, m))
}

fn parse_one(b: &[u8], timed_out: bool) -> Step {
    match b[0] {
        ESC => parse_escape(b, timed_out),
        b'\r' | b'\n' => Step::Done(1, key(Key::Enter, Mods::NONE)),
        b'\t' => Step::Done(1, key(Key::Tab, Mods::NONE)),
        0x7f | 0x08 => Step::Done(1, key(Key::Backspace, Mods::NONE)),
        0x00 => Step::Done(1, key(Key::Char(' '), Mods::CTRL)),
        c @ 0x01..=0x1a => Step::Done(1, key(Key::Char((c + 0x60) as char), Mods::CTRL)),
        c @ 0x1c..=0x1f => Step::Done(1, key(Key::Char((c + 0x40) as char), Mods::CTRL)),
        _ => parse_utf8(b, timed_out),
    }
}

fn parse_utf8(b: &[u8], timed_out: bool) -> Step {
    let len = match b[0] {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        _ => return Step::Done(1, None),
    };
    if b.len() < len {
        return if timed_out { Step::Done(b.len(), None) } else { Step::NeedMore };
    }
    match std::str::from_utf8(&b[..len]) {
        Ok(s) => Step::Done(len, key(Key::Char(s.chars().next().unwrap()), Mods::NONE)),
        Err(_) => Step::Done(1, None),
    }
}

fn parse_escape(b: &[u8], timed_out: bool) -> Step {
    if b.len() == 1 {
        return if timed_out { Step::Done(1, key(Key::Esc, Mods::NONE)) } else { Step::NeedMore };
    }
    match b[1] {
        b'[' => parse_csi(b, timed_out),
        b'O' => {
            if b.len() < 3 {
                return if timed_out { Step::Done(2, key(Key::Char('O'), Mods::ALT)) } else { Step::NeedMore };
            }
            let k = match b[2] {
                b'A' => Key::Up,
                b'B' => Key::Down,
                b'C' => Key::Right,
                b'D' => Key::Left,
                b'H' => Key::Home,
                b'F' => Key::End,
                b'P' => Key::F(1),
                b'Q' => Key::F(2),
                b'R' => Key::F(3),
                b'S' => Key::F(4),
                _ => return Step::Done(3, None),
            };
            Step::Done(3, key(k, Mods::NONE))
        }
        // String sequences: DCS, APC, OSC, PM, SOS. Terminated by ST (ESC \) or BEL.
        b'P' | b'_' | b']' | b'^' | b'X' => parse_string(b, timed_out),
        ESC => Step::Done(1, key(Key::Esc, Mods::NONE)),
        _ => {
            // Alt + key: parse the following byte(s) as a key and add Alt.
            match parse_one(&b[1..], timed_out) {
                Step::Done(n, Some(Event::Key(k, mut m))) => {
                    m.alt = true;
                    Step::Done(n + 1, key(k, m))
                }
                Step::Done(n, _) => Step::Done(n + 1, None),
                Step::NeedMore => Step::NeedMore,
            }
        }
    }
}

fn parse_string(b: &[u8], timed_out: bool) -> Step {
    let kind = b[1];
    let mut i = 2;
    let (body_end, total) = loop {
        if i >= b.len() {
            return if timed_out { Step::Done(b.len(), None) } else { Step::NeedMore };
        }
        if b[i] == 0x07 {
            break (i, i + 1);
        }
        if b[i] == ESC {
            if i + 1 >= b.len() {
                return if timed_out { Step::Done(b.len(), None) } else { Step::NeedMore };
            }
            if b[i + 1] == b'\\' {
                break (i, i + 2);
            }
        }
        i += 1;
    };
    let body = &b[2..body_end];
    let ev = match kind {
        // kitty graphics reply: ESC _ G <keys> ; <message> ESC \
        b'_' if body.first() == Some(&b'G') => {
            let msg = body.splitn(2, |&c| c == b';').nth(1).unwrap_or(b"");
            Some(Event::Reply(Reply::KittyGraphics(msg.starts_with(b"OK"))))
        }
        // XTVERSION reply: ESC P > | <text> ESC \
        b'P' if body.starts_with(b">|") => {
            Some(Event::Reply(Reply::XtVersion(String::from_utf8_lossy(&body[2..]).into_owned())))
        }
        b']' if body.starts_with(b"1337;ReportCellSize=") => iterm_cell(&body[20..]),
        _ => None,
    };
    Step::Done(total, ev)
}

/// `height;width;scale` in points. Without the scale (iTerm2 before 3.4) the
/// size in device pixels cannot be known, so the reply is of no use.
fn iterm_cell(body: &[u8]) -> Option<Event> {
    let text = std::str::from_utf8(body).ok()?;
    let mut values = text.split(';').map(|v| v.trim().parse::<f32>().ok());
    let (h, w, scale) = (values.next()??, values.next()??, values.next()??);
    let px = |points: f32| (points * scale).round();
    let (w, h) = (px(w), px(h));
    ((2.0..=1000.0).contains(&w) && (4.0..=1000.0).contains(&h))
        .then_some(Event::Reply(Reply::ItermCell { w: w as u16, h: h as u16 }))
}

fn parse_csi(b: &[u8], timed_out: bool) -> Step {
    // ESC [ <params 0x30-0x3f> <intermediates 0x20-0x2f> <final 0x40-0x7e>
    let mut i = 2;
    while i < b.len() && (0x20..=0x3f).contains(&b[i]) {
        i += 1;
    }
    if i >= b.len() {
        return if timed_out { Step::Done(b.len(), None) } else { Step::NeedMore };
    }
    let fin = b[i];
    let total = i + 1;
    if !(0x40..=0x7e).contains(&fin) {
        return Step::Done(total, None);
    }
    let params = &b[2..i];
    let private = params.first().copied().filter(|c| matches!(c, b'<' | b'?' | b'>' | b'='));
    let body = if private.is_some() { &params[1..] } else { params };
    let nums: Vec<u32> = body
        .split(|&c| c == b';')
        .map(|p| {
            // Sub-parameters ("1:2") are not needed: keep the leading number.
            let head = p.split(|&c| c == b':').next().unwrap_or(b"");
            std::str::from_utf8(head).ok().and_then(|s| s.parse().ok()).unwrap_or(0)
        })
        .collect();
    let n = |idx: usize| nums.get(idx).copied().unwrap_or(0);
    let mods = if nums.len() >= 2 { Mods::from_param(n(1)) } else { Mods::NONE };

    let ev = match (private, fin) {
        (Some(b'<'), b'M' | b'm') => parse_sgr_mouse(n(0), n(1), n(2), fin == b'M'),
        (Some(b'?'), b'c') => Some(Event::Reply(Reply::Da1 { sixel: nums.contains(&4) })),
        (Some(_), _) => None,
        (None, b't') => match n(0) {
            6 => Some(Event::Reply(Reply::CellSize { w: n(2) as u16, h: n(1) as u16 })),
            4 => Some(Event::Reply(Reply::TextAreaPx { w: n(2), h: n(1) })),
            _ => None,
        },
        (None, b'A') => key(Key::Up, mods),
        (None, b'B') => key(Key::Down, mods),
        (None, b'C') => key(Key::Right, mods),
        (None, b'D') => key(Key::Left, mods),
        (None, b'H') => key(Key::Home, mods),
        (None, b'F') => key(Key::End, mods),
        (None, b'Z') => key(Key::BackTab, Mods::NONE),
        (None, b'P') => key(Key::F(1), mods),
        (None, b'Q') => key(Key::F(2), mods),
        (None, b'S') => key(Key::F(4), mods),
        (None, b'~') => match n(0) {
            1 | 7 => key(Key::Home, mods),
            2 => key(Key::Insert, mods),
            3 => key(Key::Delete, mods),
            4 | 8 => key(Key::End, mods),
            5 => key(Key::PageUp, mods),
            6 => key(Key::PageDown, mods),
            c @ 11..=15 => key(Key::F((c - 10) as u8), mods),
            c @ 17..=21 => key(Key::F((c - 11) as u8), mods),
            c @ 23..=24 => key(Key::F((c - 12) as u8), mods),
            // Bracketed paste start: the drain loop switches to paste mode.
            200 => Some(Event::Paste(String::new())),
            _ => None,
        },
        _ => None,
    };
    Step::Done(total, ev)
}

fn parse_sgr_mouse(code: u32, x: u32, y: u32, press: bool) -> Option<Event> {
    let mods = Mods { shift: code & 4 != 0, alt: code & 8 != 0, ctrl: code & 16 != 0 };
    let motion = code & 32 != 0;
    let button = match code & 3 {
        0 => Some(Button::Left),
        1 => Some(Button::Middle),
        2 => Some(Button::Right),
        _ => None,
    };
    let kind = if code & 64 != 0 {
        match code & 3 {
            0 => MouseKind::ScrollUp,
            1 => MouseKind::ScrollDown,
            2 => MouseKind::ScrollLeft,
            _ => MouseKind::ScrollRight,
        }
    } else if motion {
        match button {
            Some(b) => MouseKind::Drag(b),
            None => MouseKind::Move,
        }
    } else {
        let b = button?;
        if press { MouseKind::Down(b) } else { MouseKind::Up(b) }
    };
    Some(Event::Mouse {
        kind,
        col: x.saturating_sub(1) as u16,
        row: y.saturating_sub(1) as u16,
        mods,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(bytes: &[u8]) -> Vec<Event> {
        let mut p = Parser::new();
        let mut out = Vec::new();
        p.feed(bytes, &mut out);
        p.flush(&mut out);
        out
    }

    #[test]
    fn plain_and_utf8_text() {
        assert_eq!(
            parse("aé日".as_bytes()),
            vec![
                Event::Key(Key::Char('a'), Mods::NONE),
                Event::Key(Key::Char('é'), Mods::NONE),
                Event::Key(Key::Char('日'), Mods::NONE),
            ]
        );
    }

    #[test]
    fn utf8_split_across_reads() {
        let mut p = Parser::new();
        let mut out = Vec::new();
        let bytes = "日".as_bytes();
        p.feed(&bytes[..1], &mut out);
        assert!(out.is_empty() && p.pending());
        p.feed(&bytes[1..], &mut out);
        assert_eq!(out, vec![Event::Key(Key::Char('日'), Mods::NONE)]);
    }

    #[test]
    fn control_keys() {
        assert_eq!(parse(b"\x0c"), vec![Event::Key(Key::Char('l'), Mods::CTRL)]);
        assert_eq!(parse(b"\x1c"), vec![Event::Key(Key::Char('\\'), Mods::CTRL)]);
        assert_eq!(parse(b"\r"), vec![Event::Key(Key::Enter, Mods::NONE)]);
        assert_eq!(parse(b"\x7f"), vec![Event::Key(Key::Backspace, Mods::NONE)]);
    }

    #[test]
    fn lone_escape_needs_timeout() {
        let mut p = Parser::new();
        let mut out = Vec::new();
        p.feed(b"\x1b", &mut out);
        assert!(out.is_empty());
        p.flush(&mut out);
        assert_eq!(out, vec![Event::Key(Key::Esc, Mods::NONE)]);
    }

    #[test]
    fn arrows_and_modifiers() {
        assert_eq!(parse(b"\x1b[A"), vec![Event::Key(Key::Up, Mods::NONE)]);
        assert_eq!(parse(b"\x1bOB"), vec![Event::Key(Key::Down, Mods::NONE)]);
        assert_eq!(parse(b"\x1b[1;3D"), vec![Event::Key(Key::Left, Mods::ALT)]);
        assert_eq!(parse(b"\x1b[5~"), vec![Event::Key(Key::PageUp, Mods::NONE)]);
        assert_eq!(parse(b"\x1b[Z"), vec![Event::Key(Key::BackTab, Mods::NONE)]);
    }

    #[test]
    fn alt_letter() {
        assert_eq!(parse(b"\x1bb"), vec![Event::Key(Key::Char('b'), Mods::ALT)]);
    }

    #[test]
    fn sgr_mouse() {
        assert_eq!(
            parse(b"\x1b[<0;10;5M\x1b[<0;10;5m"),
            vec![
                Event::Mouse { kind: MouseKind::Down(Button::Left), col: 9, row: 4, mods: Mods::NONE },
                Event::Mouse { kind: MouseKind::Up(Button::Left), col: 9, row: 4, mods: Mods::NONE },
            ]
        );
        assert_eq!(
            parse(b"\x1b[<65;1;1M"),
            vec![Event::Mouse { kind: MouseKind::ScrollDown, col: 0, row: 0, mods: Mods::NONE }]
        );
        assert_eq!(
            parse(b"\x1b[<35;3;4M"),
            vec![Event::Mouse { kind: MouseKind::Move, col: 2, row: 3, mods: Mods::NONE }]
        );
        assert_eq!(
            parse(b"\x1b[<32;3;4M"),
            vec![Event::Mouse { kind: MouseKind::Drag(Button::Left), col: 2, row: 3, mods: Mods::NONE }]
        );
    }

    #[test]
    fn bracketed_paste() {
        assert_eq!(
            parse(b"\x1b[200~hello \x1b[A world\x1b[201~x"),
            vec![
                Event::Paste("hello \x1b[A world".into()),
                Event::Key(Key::Char('x'), Mods::NONE),
            ]
        );
    }

    #[test]
    fn capability_replies() {
        assert_eq!(
            parse(b"\x1b_Gi=31;OK\x1b\\\x1b[6;34;16t\x1b[4;1700;3200t\x1bP>|iTerm2 3.6.6\x1b\\\x1b[?64;4c"),
            vec![
                Event::Reply(Reply::KittyGraphics(true)),
                Event::Reply(Reply::CellSize { w: 16, h: 34 }),
                Event::Reply(Reply::TextAreaPx { w: 3200, h: 1700 }),
                Event::Reply(Reply::XtVersion("iTerm2 3.6.6".into())),
                Event::Reply(Reply::Da1 { sixel: true }),
            ]
        );
        assert_eq!(
            parse(b"\x1b_Gi=31;ENOTSUPPORTED\x1b\\"),
            vec![Event::Reply(Reply::KittyGraphics(false))]
        );
        // iTerm2 says its cell in points and the display's scale: 8.5 x 17 at 2x.
        assert_eq!(
            parse(b"\x1b]1337;ReportCellSize=17;8.5;2\x1b\\\x1b[?62;4c"),
            vec![Event::Reply(Reply::ItermCell { w: 17, h: 34 }), Event::Reply(Reply::Da1 { sixel: true })]
        );
        // Without the scale, or with nonsense, there is nothing to use.
        assert_eq!(parse(b"\x1b]1337;ReportCellSize=17;8\x07"), vec![]);
        assert_eq!(parse(b"\x1b]1337;ReportCellSize=0;0;2\x07"), vec![]);
    }

    #[test]
    fn unknown_sequences_are_swallowed() {
        assert_eq!(parse(b"\x1b[?2026;2$y\x1b]11;rgb:0/0/0\x07a"), vec![Event::Key(Key::Char('a'), Mods::NONE)]);
    }
}
