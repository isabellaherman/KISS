//! Painters turn an RGBA frame into terminal output.

pub mod blocks;
pub mod iterm;
pub mod kitty;
pub mod sixel;
pub mod tiles;

/// A rendered page frame: premultiplied RGBA8, row-major.
pub struct Frame<'a> {
    pub rgba: &'a [u8],
    pub w: usize,
    pub h: usize,
    /// The page's text as characters, when the engine left it out of the pixels.
    pub text: Option<&'a TextGrid>,
}

/// One character of page text. `ch == '\0'` means the cell has none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextCell {
    pub ch: char,
    /// Straight (not premultiplied) RGBA.
    pub color: [u8; 4],
    pub bold: bool,
}

/// Page text snapped to the terminal's cell grid.
#[derive(Default)]
pub struct TextGrid {
    pub cols: usize,
    pub rows: usize,
    /// Frame pixels per cell.
    pub cell: (u32, u32),
    pub cells: Vec<TextCell>,
    /// Number of non-empty cells.
    pub count: usize,
}

impl TextGrid {
    /// Empty the grid and size it for a `width` x `height` pixel frame.
    pub fn reset(&mut self, width: u32, height: u32, cell: (u32, u32)) {
        self.cell = (cell.0.max(1), cell.1.max(1));
        self.cols = (width / self.cell.0) as usize;
        self.rows = (height / self.cell.1) as usize;
        self.cells.clear();
        self.cells.resize(self.cols * self.rows, TextCell::default());
        self.count = 0;
    }

    #[inline]
    pub fn get(&self, col: usize, row: usize) -> TextCell {
        if col < self.cols && row < self.rows { self.cells[row * self.cols + col] } else { TextCell::default() }
    }

    #[inline]
    pub fn set(&mut self, col: usize, row: usize, cell: TextCell) {
        if col < self.cols && row < self.rows {
            let slot = &mut self.cells[row * self.cols + col];
            self.count = self.count + (cell.ch != '\0') as usize - (slot.ch != '\0') as usize;
            *slot = cell;
        }
    }

    /// The grid as plain text, one line per row, trailing blanks trimmed.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for row in 0..self.rows {
            let line: String =
                (0..self.cols).map(|col| self.get(col, row).ch).map(|c| if c == '\0' { ' ' } else { c }).collect();
            out.push_str(line.trim_end());
            out.push('\n');
        }
        out
    }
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
    /// Frame pixels per cell, if this painter writes page text as real
    /// characters (the engine then keeps text out of the pixels).
    fn text_cell(&self) -> Option<(u32, u32)> {
        None
    }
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
