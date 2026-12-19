//! Messages between `kiss` and an out-of-process engine (the Servo helper).
//!
//! The two talk over one Unix socket. Every message is a frame: a 4-byte
//! little-endian length, a tag byte, then the fields. Hand-written on purpose:
//! the protocol is tiny and this keeps both binaries free of a serialisation
//! framework.

use std::io::{self, Read, Write};

/// Bumped whenever the wire format changes; checked in the handshake.
pub const VERSION: u32 = 1;
/// Largest frame accepted: a 16K x 16K RGBA picture is far beyond any terminal.
const MAX_FRAME: usize = 1 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Mods {
    pub shift: bool,
    pub alt: bool,
    pub ctrl: bool,
}

impl Mods {
    pub const NONE: Mods = Mods { shift: false, alt: false, ctrl: false };
    pub const CTRL: Mods = Mods { shift: false, alt: false, ctrl: true };
    pub const ALT: Mods = Mods { shift: false, alt: true, ctrl: false };

    /// xterm modifier parameter (1 + bitmask)
    pub fn from_param(p: u32) -> Mods {
        let b = p.saturating_sub(1);
        Mods { shift: b & 1 != 0, alt: b & 2 != 0, ctrl: b & 4 != 0 }
    }

    fn bits(self) -> u8 {
        self.shift as u8 | (self.alt as u8) << 1 | (self.ctrl as u8) << 2
    }

    fn from_bits(b: u8) -> Mods {
        Mods { shift: b & 1 != 0, alt: b & 2 != 0, ctrl: b & 4 != 0 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Enter,
    Tab,
    BackTab,
    Backspace,
    Esc,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    Insert,
    F(u8),
}

const PLAIN_KEYS: [Key; 14] = [
    Key::Enter,
    Key::Tab,
    Key::BackTab,
    Key::Backspace,
    Key::Esc,
    Key::Left,
    Key::Right,
    Key::Up,
    Key::Down,
    Key::Home,
    Key::End,
    Key::PageUp,
    Key::PageDown,
    Key::Delete,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Button {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pointer {
    Move,
    Down(Button),
    Up(Button),
}

/// What `kiss` asks of the engine. Coordinates are frame pixels.
#[derive(Clone, Debug, PartialEq)]
pub enum ToEngine {
    Hello { version: u32 },
    /// Frame size in pixels, and how many frame pixels one CSS pixel covers.
    /// With `text_cell` (frame pixels per terminal cell) the terminal writes
    /// the page's text itself: the engine lays text out on that grid, leaves
    /// it out of the picture, and reports it with each frame.
    Resize { width: u32, height: u32, scale: f32, text_cell: Option<(u32, u32)> },
    Navigate { url: String },
    Pointer { kind: Pointer, x: f32, y: f32, mods: Mods },
    /// Wheel movement in lines; positive `dy` scrolls up, like a mouse wheel.
    Wheel { dx: f64, dy: f64, x: f32, y: f32 },
    Key { key: Key, mods: Mods },
    Paste { text: String },
    /// Scroll the page by this many CSS pixels (positive `dy` moves down the page).
    ScrollBy { dx: f64, dy: f64 },
    ScrollTo { y: f64 },
    /// The last frame was drawn: the engine may send the next one.
    FrameDone,
    Quit,
}

/// Page text on one row of the cell grid, starting at `col`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextRun {
    pub col: u16,
    pub row: u16,
    pub color: [u8; 3],
    pub bold: bool,
    pub text: String,
}

/// What the engine tells `kiss`.
#[derive(Clone, Debug, PartialEq)]
pub enum FromEngine {
    Hello { version: u32, engine: String },
    /// A rendered page: straight RGBA8, row-major, `width * height * 4` bytes,
    /// and its text when the terminal writes that (see [`ToEngine::Resize`]).
    Frame { width: u32, height: u32, rgba: Vec<u8>, text: Vec<TextRun> },
    Url { url: String },
    Title { title: Option<String> },
    /// Text for the status line: the link under the pointer.
    Status { text: Option<String> },
    Loading { loading: bool },
    Animating { animating: bool },
    /// A text field has (or lost) the keyboard focus.
    TextInput { focused: bool },
    /// Vertical scroll position in CSS pixels.
    Scrolled { y: f64 },
    /// The page crashed, or the engine cannot go on.
    Failed { reason: String },
}

struct Writer(Vec<u8>);

impl Writer {
    fn new(tag: u8) -> Self {
        Writer(vec![0, 0, 0, 0, tag])
    }
    fn u8(mut self, v: u8) -> Self {
        self.0.push(v);
        self
    }
    fn u32(mut self, v: u32) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn f32(self, v: f32) -> Self {
        self.u32(v.to_bits())
    }
    fn f64(mut self, v: f64) -> Self {
        self.0.extend_from_slice(&v.to_bits().to_le_bytes());
        self
    }
    fn bytes(mut self, v: &[u8]) -> Self {
        self.0.extend_from_slice(&(v.len() as u32).to_le_bytes());
        self.0.extend_from_slice(v);
        self
    }
    fn str(self, v: &str) -> Self {
        self.bytes(v.as_bytes())
    }
    fn opt(self, v: &Option<String>) -> Self {
        match v {
            Some(s) => self.u8(1).str(s),
            None => self.u8(0),
        }
    }
    fn key(self, key: Key) -> Self {
        match key {
            Key::Char(c) => self.u8(0).u32(c as u32),
            Key::F(n) => self.u8(1).u32(n as u32),
            Key::Insert => self.u8(2).u32(14),
            other => {
                let index = PLAIN_KEYS.iter().position(|k| *k == other).unwrap_or(0);
                self.u8(2).u32(index as u32)
            }
        }
    }
    fn pointer(self, kind: Pointer) -> Self {
        let button = |b| match b {
            Button::Left => 0,
            Button::Middle => 1,
            Button::Right => 2,
        };
        match kind {
            Pointer::Move => self.u8(0).u8(0),
            Pointer::Down(b) => self.u8(1).u8(button(b)),
            Pointer::Up(b) => self.u8(2).u8(button(b)),
        }
    }
    fn finish(mut self) -> Vec<u8> {
        let len = (self.0.len() - 4) as u32;
        self.0[..4].copy_from_slice(&len.to_le_bytes());
        self.0
    }
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("malformed message: {what}"))
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.0.len() < n {
            return Err(bad("truncated"));
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> io::Result<f32> {
        Ok(f32::from_bits(self.u32()?))
    }
    fn f64(&mut self) -> io::Result<f64> {
        Ok(f64::from_bits(u64::from_le_bytes(self.take(8)?.try_into().unwrap())))
    }
    fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let len = self.u32()? as usize;
        self.take(len)
    }
    fn str(&mut self) -> io::Result<String> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| bad("text is not UTF-8"))
    }
    fn opt(&mut self) -> io::Result<Option<String>> {
        Ok(if self.u8()? == 1 { Some(self.str()?) } else { None })
    }
    fn bool(&mut self) -> io::Result<bool> {
        Ok(self.u8()? != 0)
    }
    fn key(&mut self) -> io::Result<Key> {
        let (kind, value) = (self.u8()?, self.u32()?);
        match kind {
            0 => char::from_u32(value).map(Key::Char).ok_or_else(|| bad("key")),
            1 => Ok(Key::F(value as u8)),
            _ if value == 14 => Ok(Key::Insert),
            _ => PLAIN_KEYS.get(value as usize).copied().ok_or_else(|| bad("key")),
        }
    }
    fn pointer(&mut self) -> io::Result<Pointer> {
        let (kind, button) = (self.u8()?, self.u8()?);
        let button = match button {
            0 => Button::Left,
            1 => Button::Middle,
            _ => Button::Right,
        };
        Ok(match kind {
            0 => Pointer::Move,
            1 => Pointer::Down(button),
            _ => Pointer::Up(button),
        })
    }
}

impl ToEngine {
    /// The message as one frame, ready to write to the socket.
    pub fn encode(&self) -> Vec<u8> {
        match self {
            ToEngine::Hello { version } => Writer::new(0).u32(*version),
            ToEngine::Resize { width, height, scale, text_cell } => {
                let (cell_w, cell_h) = text_cell.unwrap_or((0, 0));
                Writer::new(1).u32(*width).u32(*height).f32(*scale).u32(cell_w).u32(cell_h)
            }
            ToEngine::Navigate { url } => Writer::new(2).str(url),
            ToEngine::Pointer { kind, x, y, mods } => Writer::new(3).pointer(*kind).f32(*x).f32(*y).u8(mods.bits()),
            ToEngine::Wheel { dx, dy, x, y } => Writer::new(4).f64(*dx).f64(*dy).f32(*x).f32(*y),
            ToEngine::Key { key, mods } => Writer::new(5).key(*key).u8(mods.bits()),
            ToEngine::Paste { text } => Writer::new(6).str(text),
            ToEngine::ScrollBy { dx, dy } => Writer::new(7).f64(*dx).f64(*dy),
            ToEngine::ScrollTo { y } => Writer::new(8).f64(*y),
            ToEngine::FrameDone => Writer::new(9),
            ToEngine::Quit => Writer::new(10),
        }
        .finish()
    }

    fn decode(payload: &[u8]) -> io::Result<Self> {
        let mut r = Reader(payload);
        Ok(match r.u8()? {
            0 => ToEngine::Hello { version: r.u32()? },
            1 => {
                let (width, height, scale) = (r.u32()?, r.u32()?, r.f32()?);
                let cell = (r.u32()?, r.u32()?);
                ToEngine::Resize { width, height, scale, text_cell: (cell.0 > 0 && cell.1 > 0).then_some(cell) }
            }
            2 => ToEngine::Navigate { url: r.str()? },
            3 => ToEngine::Pointer { kind: r.pointer()?, x: r.f32()?, y: r.f32()?, mods: Mods::from_bits(r.u8()?) },
            4 => ToEngine::Wheel { dx: r.f64()?, dy: r.f64()?, x: r.f32()?, y: r.f32()? },
            5 => ToEngine::Key { key: r.key()?, mods: Mods::from_bits(r.u8()?) },
            6 => ToEngine::Paste { text: r.str()? },
            7 => ToEngine::ScrollBy { dx: r.f64()?, dy: r.f64()? },
            8 => ToEngine::ScrollTo { y: r.f64()? },
            9 => ToEngine::FrameDone,
            10 => ToEngine::Quit,
            _ => return Err(bad("unknown request")),
        })
    }

    pub fn read(from: &mut impl Read) -> io::Result<Self> {
        Self::decode(&read_frame(from)?)
    }
}

impl FromEngine {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            FromEngine::Hello { version, engine } => Writer::new(0).u32(*version).str(engine),
            FromEngine::Frame { width, height, rgba, text } => {
                let mut w = Writer::new(1).u32(*width).u32(*height).bytes(rgba).u32(text.len() as u32);
                for run in text {
                    w = w.u32(run.col as u32 | (run.row as u32) << 16);
                    w = w.u8(run.color[0]).u8(run.color[1]).u8(run.color[2]).u8(run.bold as u8).str(&run.text);
                }
                w
            }
            FromEngine::Url { url } => Writer::new(2).str(url),
            FromEngine::Title { title } => Writer::new(3).opt(title),
            FromEngine::Status { text } => Writer::new(4).opt(text),
            FromEngine::Loading { loading } => Writer::new(5).u8(*loading as u8),
            FromEngine::Animating { animating } => Writer::new(6).u8(*animating as u8),
            FromEngine::TextInput { focused } => Writer::new(7).u8(*focused as u8),
            FromEngine::Scrolled { y } => Writer::new(8).f64(*y),
            FromEngine::Failed { reason } => Writer::new(9).str(reason),
        }
        .finish()
    }

    fn decode(payload: &[u8]) -> io::Result<Self> {
        let mut r = Reader(payload);
        Ok(match r.u8()? {
            0 => FromEngine::Hello { version: r.u32()?, engine: r.str()? },
            1 => {
                let (width, height) = (r.u32()?, r.u32()?);
                let rgba = r.bytes()?.to_vec();
                if rgba.len() as u64 != width as u64 * height as u64 * 4 {
                    return Err(bad("frame size does not match its pixels"));
                }
                let mut text = Vec::new();
                for _ in 0..r.u32()? {
                    let at = r.u32()?;
                    let color = [r.u8()?, r.u8()?, r.u8()?];
                    text.push(TextRun { col: at as u16, row: (at >> 16) as u16, color, bold: r.bool()?, text: r.str()? });
                }
                FromEngine::Frame { width, height, rgba, text }
            }
            2 => FromEngine::Url { url: r.str()? },
            3 => FromEngine::Title { title: r.opt()? },
            4 => FromEngine::Status { text: r.opt()? },
            5 => FromEngine::Loading { loading: r.bool()? },
            6 => FromEngine::Animating { animating: r.bool()? },
            7 => FromEngine::TextInput { focused: r.bool()? },
            8 => FromEngine::Scrolled { y: r.f64()? },
            9 => FromEngine::Failed { reason: r.str()? },
            _ => return Err(bad("unknown event")),
        })
    }

    pub fn read(from: &mut impl Read) -> io::Result<Self> {
        Self::decode(&read_frame(from)?)
    }
}

/// Read one frame's payload. An `UnexpectedEof` error means the other side is gone.
fn read_frame(from: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut len = [0u8; 4];
    from.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len == 0 || len > MAX_FRAME {
        return Err(bad("frame length"));
    }
    let mut payload = vec![0u8; len];
    from.read_exact(&mut payload)?;
    Ok(payload)
}

/// Write an encoded message.
pub fn send(to: &mut impl Write, frame: &[u8]) -> io::Result<()> {
    to.write_all(frame)?;
    to.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn requests() -> Vec<ToEngine> {
        let mut all = vec![
            ToEngine::Hello { version: VERSION },
            ToEngine::Resize { width: 1280, height: 800, scale: 0.25, text_cell: None },
            ToEngine::Resize { width: 220, height: 160, scale: 0.25, text_cell: Some((2, 4)) },
            ToEngine::Navigate { url: "https://example.com/a?b=ç".into() },
            ToEngine::Pointer { kind: Pointer::Move, x: 1.5, y: -2.0, mods: Mods::NONE },
            ToEngine::Pointer { kind: Pointer::Down(Button::Right), x: 10.0, y: 20.0, mods: Mods::CTRL },
            ToEngine::Pointer { kind: Pointer::Up(Button::Middle), x: 0.0, y: 0.0, mods: Mods { shift: true, alt: true, ctrl: false } },
            ToEngine::Wheel { dx: 0.0, dy: -3.0, x: 4.0, y: 5.0 },
            ToEngine::Paste { text: "colar\nduas linhas".into() },
            ToEngine::ScrollBy { dx: 0.0, dy: 480.5 },
            ToEngine::ScrollTo { y: 1e9 },
            ToEngine::FrameDone,
            ToEngine::Quit,
        ];
        for key in PLAIN_KEYS.iter().copied().chain([Key::Insert, Key::F(5), Key::Char('a'), Key::Char('日')]) {
            all.push(ToEngine::Key { key, mods: Mods::ALT });
        }
        all
    }

    fn events() -> Vec<FromEngine> {
        vec![
            FromEngine::Hello { version: VERSION, engine: "servo 0.9".into() },
            FromEngine::Frame { width: 2, height: 1, rgba: vec![1, 2, 3, 255, 4, 5, 6, 255], text: Vec::new() },
            FromEngine::Frame {
                width: 1,
                height: 1,
                rgba: vec![0, 0, 0, 255],
                text: vec![
                    TextRun { col: 3, row: 65535, color: [1, 2, 3], bold: true, text: "olá 日本".into() },
                    TextRun { col: 0, row: 0, color: [255, 255, 255], bold: false, text: String::new() },
                ],
            },
            FromEngine::Url { url: "https://example.com/".into() },
            FromEngine::Title { title: Some("Título".into()) },
            FromEngine::Title { title: None },
            FromEngine::Status { text: Some("https://example.com/next".into()) },
            FromEngine::Status { text: None },
            FromEngine::Loading { loading: true },
            FromEngine::Animating { animating: false },
            FromEngine::TextInput { focused: true },
            FromEngine::Scrolled { y: 1234.5 },
            FromEngine::Failed { reason: "crashed".into() },
        ]
    }

    #[test]
    fn requests_survive_the_wire() {
        let mut wire = Vec::new();
        for msg in requests() {
            send(&mut wire, &msg.encode()).unwrap();
        }
        let mut stream = wire.as_slice();
        for msg in requests() {
            assert_eq!(ToEngine::read(&mut stream).unwrap(), msg);
        }
        assert_eq!(ToEngine::read(&mut stream).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn events_survive_the_wire() {
        let mut wire = Vec::new();
        for msg in events() {
            send(&mut wire, &msg.encode()).unwrap();
        }
        let mut stream = wire.as_slice();
        for msg in events() {
            assert_eq!(FromEngine::read(&mut stream).unwrap(), msg);
        }
    }

    #[test]
    fn garbage_is_an_error_not_a_panic() {
        // Unknown tag, truncated fields, a frame whose pixels do not match its size.
        for payload in [&[99u8][..], &[1, 1, 0], &[2, 255, 255, 255, 255], &[]] {
            let mut wire = (payload.len() as u32).to_le_bytes().to_vec();
            wire.extend_from_slice(payload);
            assert!(ToEngine::read(&mut wire.as_slice()).is_err(), "{payload:?}");
        }
        let lying = FromEngine::Frame { width: 2, height: 2, rgba: vec![0; 16], text: Vec::new() }.encode();
        let mut short = lying.clone();
        short[5] = 3; // claim width 3
        assert!(FromEngine::read(&mut short.as_slice()).is_err());
        // A text run count with no runs behind it.
        let mut runs = lying.clone();
        let at = runs.len() - 4;
        runs[at] = 9;
        assert!(FromEngine::read(&mut runs.as_slice()).is_err());
        // An absurd length must not allocate.
        let huge = [0xFF, 0xFF, 0xFF, 0xFF, 0];
        assert!(FromEngine::read(&mut &huge[..]).is_err());
    }
}
