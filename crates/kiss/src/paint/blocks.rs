//! Universal painter: quadrant block characters with 24-bit colour.
//!
//! Each cell shows 2x4 frame pixels as four quadrants reduced to two colours
//! (foreground glyph + background). Where the page has text, the cell shows
//! the real character over the averaged background instead. Only cells that
//! changed since the previous frame are written, so idle pages cost nothing
//! and it stays cheap over SSH.

use unicode_width::UnicodeWidthChar;

use super::{Area, Frame, Painter, TextCell, over_white, push_goto, push_num};

/// Indexed by quadrant mask: bit0 top-left, bit1 top-right, bit2 bottom-left, bit3 bottom-right.
const GLYPHS: [char; 16] = [' ', '▘', '▝', '▀', '▖', '▌', '▞', '▛', '▗', '▚', '▐', '▜', '▄', '▙', '▟', '█'];

/// Frame pixels per cell.
const CELL: (u32, u32) = (2, 4);

/// Quadrants closer than this (squared RGB distance) are drawn as one flat colour.
const FLAT_THRESHOLD: i32 = 3 * 10 * 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cell {
    pub ch: char,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    pub bold: bool,
}

/// Not drawn yet: differs from anything a frame can produce.
const UNKNOWN: Cell = Cell { ch: '\0', fg: [0; 3], bg: [0; 3], bold: false };
/// The right half of a double-width character: nothing is written here.
const CONTINUATION: Cell = Cell { ch: '\u{7f}', fg: [0; 3], bg: [0; 3], bold: false };

#[derive(Default)]
pub struct BlockPainter {
    prev: Vec<Cell>,
    dims: (u16, u16),
}

impl BlockPainter {
    pub fn new() -> Self {
        Self::default()
    }
}

#[inline]
fn dist(a: [i32; 3], b: [i32; 3]) -> i32 {
    let (dr, dg, db) = (a[0] - b[0], a[1] - b[1], a[2] - b[2]);
    dr * dr + dg * dg + db * db
}

/// Reduce the 2x4 pixels of one cell to a glyph and two colours.
#[inline]
pub fn cell_from_pixels(frame: &Frame, cx: usize, cy: usize) -> Cell {
    // Quadrant colour = average of its two stacked pixels.
    let mut q = [[0i32; 3]; 4];
    for (qi, quad) in q.iter_mut().enumerate() {
        let x = cx * 2 + (qi & 1);
        let y = cy * 4 + (qi >> 1) * 2;
        let i0 = (y * frame.w + x) * 4;
        let i1 = i0 + frame.w * 4;
        let a = over_white(&frame.rgba[i0..i0 + 4]);
        let b = over_white(&frame.rgba[i1..i1 + 4]);
        for c in 0..3 {
            quad[c] = (a[c] as i32 + b[c] as i32) / 2;
        }
    }

    // The two most different quadrants seed the two colour groups.
    let (mut best, mut seed) = (-1, (0, 0));
    for i in 0..4 {
        for j in i + 1..4 {
            let d = dist(q[i], q[j]);
            if d > best {
                best = d;
                seed = (i, j);
            }
        }
    }

    if best < FLAT_THRESHOLD {
        let mut avg = [0u8; 3];
        for c in 0..3 {
            avg[c] = ((q[0][c] + q[1][c] + q[2][c] + q[3][c]) / 4) as u8;
        }
        return Cell { ch: ' ', fg: avg, bg: avg, bold: false };
    }

    let (mut mask, mut fg, mut bg, mut nfg, mut nbg) = (0u8, [0i32; 3], [0i32; 3], 0, 0);
    for i in 0..4 {
        if dist(q[i], q[seed.0]) <= dist(q[i], q[seed.1]) {
            mask |= 1 << i;
            nfg += 1;
            for c in 0..3 {
                fg[c] += q[i][c];
            }
        } else {
            nbg += 1;
            for c in 0..3 {
                bg[c] += q[i][c];
            }
        }
    }
    let avg = |sum: [i32; 3], n: i32| [(sum[0] / n) as u8, (sum[1] / n) as u8, (sum[2] / n) as u8];
    Cell { ch: GLYPHS[mask as usize], fg: avg(fg, nfg.max(1)), bg: avg(bg, nbg.max(1)), bold: false }
}

/// A cell showing a character of page text over the cell's average colour.
#[inline]
fn text_cell(pixels: Cell, text: TextCell) -> Cell {
    // How much of the cell the quadrant glyph's foreground covers.
    let covered = GLYPHS.iter().position(|g| *g == pixels.ch).map_or(0, |mask| (mask as u32).count_ones()) as i32;
    let mut bg = [0u8; 3];
    let mut fg = [0u8; 3];
    let alpha = text.color[3] as i32;
    for c in 0..3 {
        let base = (pixels.fg[c] as i32 * covered + pixels.bg[c] as i32 * (4 - covered)) / 4;
        bg[c] = base as u8;
        fg[c] = (base + (text.color[c] as i32 - base) * alpha / 255) as u8;
    }
    Cell { ch: text.ch, fg, bg, bold: text.bold }
}

#[inline]
fn push_rgb(out: &mut Vec<u8>, prefix: &[u8], c: [u8; 3]) {
    out.extend_from_slice(prefix);
    push_num(out, c[0] as u32);
    out.push(b';');
    push_num(out, c[1] as u32);
    out.push(b';');
    push_num(out, c[2] as u32);
    out.push(b'm');
}

impl Painter for BlockPainter {
    fn frame_size(&self, area: Area) -> (u32, u32) {
        (area.cols as u32 * CELL.0, area.rows as u32 * CELL.1)
    }

    fn text_cell(&self) -> Option<(u32, u32)> {
        Some(CELL)
    }

    fn paint(&mut self, frame: &Frame, area: Area, out: &mut Vec<u8>) {
        let (cols, rows) = (area.cols as usize, area.rows as usize);
        if frame.w < cols * 2 || frame.h < rows * 4 {
            return;
        }
        if self.dims != (area.cols, area.rows) || self.prev.len() != cols * rows {
            self.dims = (area.cols, area.rows);
            self.prev = vec![UNKNOWN; cols * rows];
        }

        // SGR state is reset at the start of every frame so we never depend on
        // what the chrome (nav bar, status line) left behind.
        let (mut cur_fg, mut cur_bg): (Option<[u8; 3]>, Option<[u8; 3]>) = (None, None);
        let mut cur_bold = false;
        let mut wrote_any = false;
        let text = frame.text.filter(|t| t.count > 0 && t.cell == CELL);
        let mut utf8 = [0u8; 4];

        for cy in 0..rows {
            let mut cursor_at: Option<usize> = None;
            let mut continuation = false;
            for cx in 0..cols {
                let mut cell = cell_from_pixels(frame, cx, cy);
                if std::mem::take(&mut continuation) {
                    cell = CONTINUATION;
                } else if let Some(t) = text.map(|t| t.get(cx, cy)).filter(|t| t.ch != '\0') {
                    let wide = t.ch.width() == Some(2);
                    if !wide || cx + 1 < cols {
                        cell = text_cell(cell, t);
                        continuation = wide;
                    }
                }
                let slot = &mut self.prev[cy * cols + cx];
                if *slot == cell {
                    continue;
                }
                *slot = cell;
                if cell == CONTINUATION {
                    continue; // drawn by the wide character to its left
                }

                if !wrote_any {
                    out.extend_from_slice(b"\x1b[0m");
                    wrote_any = true;
                }
                if cursor_at != Some(cx) {
                    push_goto(out, area.row + cy as u16, area.col + cx as u16);
                }
                if cur_bg != Some(cell.bg) {
                    push_rgb(out, b"\x1b[48;2;", cell.bg);
                    cur_bg = Some(cell.bg);
                }
                if cell.ch != ' ' && cur_fg != Some(cell.fg) {
                    push_rgb(out, b"\x1b[38;2;", cell.fg);
                    cur_fg = Some(cell.fg);
                }
                if cell.bold != cur_bold {
                    out.extend_from_slice(if cell.bold { b"\x1b[1m" } else { b"\x1b[22m" });
                    cur_bold = cell.bold;
                }
                out.extend_from_slice(cell.ch.encode_utf8(&mut utf8).as_bytes());
                // Terminals disagree about the width of some characters: after
                // a wide one, place the cursor explicitly.
                cursor_at = (!continuation).then_some(cx + 1);
            }
        }
        if wrote_any {
            out.extend_from_slice(b"\x1b[0m");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build an opaque frame for a `cols` x `rows` cell grid from a pixel function.
    fn frame(cols: usize, rows: usize, f: impl Fn(usize, usize) -> [u8; 3]) -> (Vec<u8>, usize, usize) {
        let (w, h) = (cols * 2, rows * 4);
        let mut px = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                let c = f(x, y);
                px.extend_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
        (px, w, h)
    }

    const AREA: Area = Area { col: 0, row: 0, cols: 4, rows: 2 };

    fn screen(bytes: &[u8]) -> vt100::Parser {
        let mut p = vt100::Parser::new(2.try_into().unwrap(), 4.try_into().unwrap(), 0);
        p.process(bytes);
        p
    }

    #[test]
    fn flat_colour_becomes_background_spaces() {
        let (px, w, h) = frame(4, 2, |_, _| [10, 20, 30]);
        let mut out = Vec::new();
        BlockPainter::new().paint(&Frame { rgba: &px, w, h, text: None }, AREA, &mut out);
        let p = screen(&out);
        for row in 0..2 {
            for col in 0..4 {
                let cell = p.screen().cell(row, col).unwrap();
                assert_eq!(cell.contents(), " ");
                assert_eq!(cell.bgcolor(), vt100::Color::Rgb(10, 20, 30));
            }
        }
    }

    #[test]
    fn left_right_split_uses_half_block() {
        // Left pixel column black, right pixel column white, in every cell.
        let (px, w, h) = frame(4, 2, |x, _| if x % 2 == 0 { [0, 0, 0] } else { [255, 255, 255] });
        let mut out = Vec::new();
        BlockPainter::new().paint(&Frame { rgba: &px, w, h, text: None }, AREA, &mut out);
        let p = screen(&out);
        let cell = p.screen().cell(0, 0).unwrap();
        // Either half block is correct as long as the colours match the halves.
        match cell.contents() {
            "▌" => {
                assert_eq!(cell.fgcolor(), vt100::Color::Rgb(0, 0, 0));
                assert_eq!(cell.bgcolor(), vt100::Color::Rgb(255, 255, 255));
            }
            "▐" => {
                assert_eq!(cell.fgcolor(), vt100::Color::Rgb(255, 255, 255));
                assert_eq!(cell.bgcolor(), vt100::Color::Rgb(0, 0, 0));
            }
            other => panic!("unexpected glyph {other:?}"),
        }
    }

    #[test]
    fn transparent_pixels_show_white() {
        let px = vec![0u8; 8 * 8 * 4];
        let mut out = Vec::new();
        BlockPainter::new().paint(&Frame { rgba: &px, w: 8, h: 8, text: None }, AREA, &mut out);
        let p = screen(&out);
        assert_eq!(p.screen().cell(1, 3).unwrap().bgcolor(), vt100::Color::Rgb(255, 255, 255));
    }

    #[test]
    fn unchanged_frame_writes_nothing() {
        let (px, w, h) = frame(4, 2, |x, y| [(x * 30) as u8, (y * 30) as u8, 0]);
        let mut painter = BlockPainter::new();
        let mut out = Vec::new();
        painter.paint(&Frame { rgba: &px, w, h, text: None }, AREA, &mut out);
        assert!(!out.is_empty());
        out.clear();
        painter.paint(&Frame { rgba: &px, w, h, text: None }, AREA, &mut out);
        assert!(out.is_empty(), "second identical frame must produce no output");
    }

    #[test]
    fn only_changed_cells_are_rewritten() {
        let (mut px, w, h) = frame(4, 2, |_, _| [0, 0, 0]);
        let mut painter = BlockPainter::new();
        let mut out = Vec::new();
        painter.paint(&Frame { rgba: &px, w, h, text: None }, AREA, &mut out);
        // Turn the bottom-right cell red.
        for y in 4..8 {
            for x in 6..8 {
                let i = (y * w + x) * 4;
                px[i..i + 3].copy_from_slice(&[200, 0, 0]);
            }
        }
        out.clear();
        painter.paint(&Frame { rgba: &px, w, h, text: None }, AREA, &mut out);
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("\x1b[2;4H"), "must jump straight to the changed cell: {text:?}");
        assert_eq!(text.matches('H').count(), 1, "only one cursor move expected: {text:?}");
    }

    fn grid(cols: usize, rows: usize, chars: &[(usize, usize, char)]) -> super::super::TextGrid {
        let mut grid = super::super::TextGrid::default();
        grid.reset(cols as u32 * 2, rows as u32 * 4, CELL);
        for &(col, row, ch) in chars {
            grid.set(col, row, TextCell { ch, color: [200, 0, 0, 255], bold: ch == 'B' });
        }
        grid
    }

    #[test]
    fn page_text_is_written_as_characters() {
        let (px, w, h) = frame(4, 2, |_, _| [250, 250, 250]);
        let text = grid(4, 2, &[(1, 0, 'o'), (2, 0, 'B')]);
        let mut out = Vec::new();
        BlockPainter::new().paint(&Frame { rgba: &px, w, h, text: Some(&text) }, AREA, &mut out);
        let p = screen(&out);
        let cell = p.screen().cell(0, 1).unwrap();
        assert_eq!(cell.contents(), "o");
        assert_eq!(cell.fgcolor(), vt100::Color::Rgb(200, 0, 0));
        assert_eq!(cell.bgcolor(), vt100::Color::Rgb(250, 250, 250));
        assert!(!cell.bold());
        assert!(p.screen().cell(0, 2).unwrap().bold());
        assert!(!p.screen().cell(0, 3).unwrap().bold(), "bold must not leak into the next cell");
        assert_eq!(p.screen().cell(1, 1).unwrap().contents(), " ");
    }

    #[test]
    fn wide_characters_take_two_cells_and_are_replaced_cleanly() {
        let (px, w, h) = frame(4, 2, |_, _| [255, 255, 255]);
        let mut painter = BlockPainter::new();
        let mut out = Vec::new();
        let text = grid(4, 2, &[(0, 0, '漢'), (2, 0, 'x'), (3, 1, '字')]);
        painter.paint(&Frame { rgba: &px, w, h, text: Some(&text) }, AREA, &mut out);
        let mut p = screen(&out);
        assert_eq!(p.screen().cell(0, 0).unwrap().contents(), "漢");
        assert_eq!(p.screen().cell(0, 2).unwrap().contents(), "x");
        // No room for a wide character in the last column: the cell stays pixels.
        assert_eq!(p.screen().cell(1, 3).unwrap().contents(), " ");

        // The wide character goes away: both of its cells must be redrawn.
        out.clear();
        let text = grid(4, 2, &[(1, 0, 'y'), (2, 0, 'x')]);
        painter.paint(&Frame { rgba: &px, w, h, text: Some(&text) }, AREA, &mut out);
        p.process(&out);
        assert_eq!(p.screen().cell(0, 0).unwrap().contents(), " ");
        assert_eq!(p.screen().cell(0, 1).unwrap().contents(), "y");
        assert_eq!(p.screen().cell(0, 2).unwrap().contents(), "x");
    }

    #[test]
    fn translucent_text_blends_with_the_background() {
        let (px, w, h) = frame(4, 2, |_, _| [0, 0, 0]);
        let mut text = grid(4, 2, &[]);
        text.set(0, 0, TextCell { ch: 'a', color: [255, 255, 255, 128], bold: false });
        let mut out = Vec::new();
        BlockPainter::new().paint(&Frame { rgba: &px, w, h, text: Some(&text) }, AREA, &mut out);
        assert_eq!(screen(&out).screen().cell(0, 0).unwrap().fgcolor(), vt100::Color::Rgb(128, 128, 128));
    }
}
