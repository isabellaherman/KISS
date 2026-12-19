//! Painters turn an RGBA frame into terminal output.

pub mod blocks;
pub mod iterm;
pub mod kitty;
pub mod tiles;

/// A rendered page frame: premultiplied RGBA8, row-major.
pub struct Frame<'a> {
    pub rgba: &'a [u8],
    pub w: usize,
    pub h: usize,
}

/// A rectangle of terminal cells (zero-based).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Area {
    pub col: u16,
    pub row: u16,
    pub cols: u16,
    pub rows: u16,
}

pub trait Painter {
    /// Frame size in pixels this painter wants for `area`.
    fn frame_size(&self, area: Area) -> (u32, u32);
    /// Append the escape sequences that bring the terminal up to date with `frame`.
    fn paint(&mut self, frame: &Frame, area: Area, out: &mut Vec<u8>);
}

/// Composite a premultiplied RGBA pixel over white.
#[inline(always)]
pub fn over_white(px: &[u8]) -> [u8; 3] {
    let inv = 255 - px[3];
    [px[0].saturating_add(inv), px[1].saturating_add(inv), px[2].saturating_add(inv)]
}

/// Append a decimal number without going through `fmt`.
#[inline]
pub fn push_num(out: &mut Vec<u8>, mut n: u32) {
    let mut tmp = [0u8; 10];
    let mut i = tmp.len();
    loop {
        i -= 1;
        tmp[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(&tmp[i..]);
}

/// Move the cursor to a zero-based cell.
#[inline]
pub fn push_goto(out: &mut Vec<u8>, row: u16, col: u16) {
    out.extend_from_slice(b"\x1b[");
    push_num(out, row as u32 + 1);
    out.push(b';');
    push_num(out, col as u32 + 1);
    out.push(b'H');
}
