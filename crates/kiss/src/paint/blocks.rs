//! Universal painter: quadrant block characters with 24-bit colour.
//!
//! Each cell shows 2x4 frame pixels as four quadrants reduced to two colours
//! (foreground glyph + background). Only cells that changed since the previous
//! frame are written, so idle pages cost nothing and it stays cheap over SSH.

use super::{Area, Frame, Painter, over_white, push_goto, push_num};

/// Indexed by quadrant mask: bit0 top-left, bit1 top-right, bit2 bottom-left, bit3 bottom-right.
const GLYPHS: [&str; 16] = [
    " ", "▘", "▝", "▀", "▖", "▌", "▞", "▛", "▗", "▚", "▐", "▜", "▄", "▙", "▟", "█",
];

/// Quadrants closer than this (squared RGB distance) are drawn as one flat colour.
const FLAT_THRESHOLD: i32 = 3 * 10 * 10;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cell {
    pub glyph: u8,
    pub fg: [u8; 3],
    pub bg: [u8; 3],
}

const UNKNOWN: Cell = Cell { glyph: 255, fg: [0; 3], bg: [0; 3] };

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
        return Cell { glyph: 0, fg: avg, bg: avg };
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
    Cell { glyph: mask, fg: avg(fg, nfg.max(1)), bg: avg(bg, nbg.max(1)) }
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
        (area.cols as u32 * 2, area.rows as u32 * 4)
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
        let mut wrote_any = false;

        for cy in 0..rows {
            let mut cursor_at: Option<usize> = None;
            for cx in 0..cols {
                let cell = cell_from_pixels(frame, cx, cy);
                let slot = &mut self.prev[cy * cols + cx];
                if *slot == cell {
                    continue;
                }
                *slot = cell;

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
                if cell.glyph != 0 && cur_fg != Some(cell.fg) {
                    push_rgb(out, b"\x1b[38;2;", cell.fg);
                    cur_fg = Some(cell.fg);
                }
                out.extend_from_slice(GLYPHS[cell.glyph as usize].as_bytes());
                cursor_at = Some(cx + 1);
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
        BlockPainter::new().paint(&Frame { rgba: &px, w, h }, AREA, &mut out);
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
        BlockPainter::new().paint(&Frame { rgba: &px, w, h }, AREA, &mut out);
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
        BlockPainter::new().paint(&Frame { rgba: &px, w: 8, h: 8 }, AREA, &mut out);
        let p = screen(&out);
        assert_eq!(p.screen().cell(1, 3).unwrap().bgcolor(), vt100::Color::Rgb(255, 255, 255));
    }

    #[test]
    fn unchanged_frame_writes_nothing() {
        let (px, w, h) = frame(4, 2, |x, y| [(x * 30) as u8, (y * 30) as u8, 0]);
        let mut painter = BlockPainter::new();
        let mut out = Vec::new();
        painter.paint(&Frame { rgba: &px, w, h }, AREA, &mut out);
        assert!(!out.is_empty());
        out.clear();
        painter.paint(&Frame { rgba: &px, w, h }, AREA, &mut out);
        assert!(out.is_empty(), "second identical frame must produce no output");
    }

    #[test]
    fn only_changed_cells_are_rewritten() {
        let (mut px, w, h) = frame(4, 2, |_, _| [0, 0, 0]);
        let mut painter = BlockPainter::new();
        let mut out = Vec::new();
        painter.paint(&Frame { rgba: &px, w, h }, AREA, &mut out);
        // Turn the bottom-right cell red.
        for y in 4..8 {
            for x in 6..8 {
                let i = (y * w + x) * 4;
                px[i..i + 3].copy_from_slice(&[200, 0, 0]);
            }
        }
        out.clear();
        painter.paint(&Frame { rgba: &px, w, h }, AREA, &mut out);
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("\x1b[2;4H"), "must jump straight to the changed cell: {text:?}");
        assert_eq!(text.matches('H').count(), 1, "only one cursor move expected: {text:?}");
    }
}
