//! Sixel painter: real pixels for terminals that have neither the kitty
//! graphics protocol nor anything better (older iTerm2, Konsole, Windows
//! Terminal, foot, xterm).
//!
//! Sixel is an old DEC format: at most 256 colours per image, sent as text,
//! six pixel rows at a time, one pass per colour. It is heavier on the wire
//! than a PNG and photographs lose colours, but terminals show it without
//! asking the user anything, which iTerm2 does not do for inline image files.
//!
//! A sixel image has no size in cells: the terminal lays it over as many cells
//! as its pixels cover. Tiles therefore only line up when `cell` is the
//! terminal's true cell size in device pixels.

use super::tiles::{Tile, Tiles, tile_rgb};
use super::{Area, Frame, Painter, push_goto, push_num};

const TILE: (u16, u16) = (40, 8);
const MAX_COLORS: usize = 256;

pub struct SixelPainter {
    cell: (u16, u16),
    tiles: Tiles,
    /// One per thread: tiles are independent, and encoding them is most of
    /// the cost of a frame, so a screenful is shared out.
    workers: Vec<Worker>,
}

#[derive(Default)]
struct Worker {
    rgb: Vec<u8>,
    encoder: Encoder,
    out: Vec<u8>,
}

impl Worker {
    fn paint(&mut self, frame: &Frame, tiles: &[Tile]) {
        self.out.clear();
        for tile in tiles {
            tile_rgb(frame, tile, &mut self.rgb);
            push_goto(&mut self.out, tile.row, tile.col);
            self.encoder.encode(&self.rgb, tile.w, tile.h, &mut self.out);
        }
    }
}

impl SixelPainter {
    pub fn new(cell: (u16, u16)) -> Self {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
        Self { cell, tiles: Tiles::default(), workers: (0..threads).map(|_| Worker::default()).collect() }
    }
}

impl Painter for SixelPainter {
    fn frame_size(&self, area: Area) -> (u32, u32) {
        (area.cols as u32 * self.cell.0 as u32, area.rows as u32 * self.cell.1 as u32)
    }

    fn paint(&mut self, frame: &Frame, area: Area, out: &mut Vec<u8>) {
        let dirty = self.tiles.dirty(frame, area, TILE);
        if dirty.is_empty() {
            return;
        }
        // Consecutive tiles per worker, so that joining the outputs in worker
        // order is the tiles in screen order.
        let share = dirty.len().div_ceil(self.workers.len());
        let mut jobs = self.workers.iter_mut().zip(dirty.chunks(share));
        let (first, first_tiles) = jobs.next().expect("at least one worker and one tile");
        std::thread::scope(|scope| {
            for (worker, tiles) in jobs {
                scope.spawn(move || worker.paint(frame, tiles));
            }
            first.paint(frame, first_tiles);
        });
        for worker in self.workers.iter().take(dirty.len().div_ceil(share)) {
            out.extend_from_slice(&worker.out);
        }
    }
}

/// A stretch of columns in one band where a colour paints the same rows.
#[derive(Clone, Copy)]
struct Run {
    x: u32,
    len: u32,
    bits: u8,
}

/// Turns RGB pixels into one sixel image. Keeps its buffers between images.
#[derive(Default)]
pub struct Encoder {
    quantizer: Quantizer,
    /// Palette index of every pixel.
    index: Vec<u8>,
    palette: Vec<[u8; 3]>,
    /// Per colour, where it paints in the band being written, left to right.
    runs: Vec<Vec<Run>>,
    /// Colours used in the band, in order of first use.
    present: Vec<u8>,
}

/// Append `count` times the sixel character for `bits`, run-length encoded
/// when that is shorter.
#[inline]
fn push_sixels(out: &mut Vec<u8>, bits: u8, count: u32) {
    let ch = 63 + bits;
    if count > 3 {
        out.push(b'!');
        push_num(out, count);
        out.push(ch);
    } else {
        out.extend(std::iter::repeat_n(ch, count as usize));
    }
}

impl Encoder {
    /// Append `rgb` (`w` x `h`, 3 bytes a pixel) to `out` as a sixel image.
    pub fn encode(&mut self, rgb: &[u8], w: usize, h: usize, out: &mut Vec<u8>) {
        if w == 0 || h == 0 || rgb.len() < w * h * 3 {
            return;
        }
        self.quantizer.quantize(&rgb[..w * h * 3], &mut self.index, &mut self.palette);

        // DCS q, then the raster attributes: square pixels and the image size.
        out.extend_from_slice(b"\x1bPq\"1;1;");
        push_num(out, w as u32);
        out.push(b';');
        push_num(out, h as u32);
        // Colours are given in percent of full intensity.
        for (i, color) in self.palette.iter().enumerate() {
            out.push(b'#');
            push_num(out, i as u32);
            out.extend_from_slice(b";2");
            for &channel in color {
                out.push(b';');
                push_num(out, (channel as u32 * 100 + 127) / 255);
            }
        }
        if self.runs.len() < self.palette.len() {
            self.runs.resize_with(self.palette.len(), Vec::new);
        }

        let mut y = 0;
        while y < h {
            let rows = (h - y).min(6);
            let band = &self.index[y * w..(y + rows) * w];
            let full = (1u8 << rows) - 1;
            self.present.clear();

            // Column by column, note which colour paints which of the six
            // rows; a colour that paints the same rows as in the column
            // before just extends its run. The work is proportional to what
            // is on the page, not to the number of colours.
            for x in 0..w {
                let first = band[x];
                let mut column = [(first, 1u8); 6];
                let mut used = 1;
                for r in 1..rows {
                    let color = band[r * w + x];
                    match column[..used].iter_mut().find(|slot| slot.0 == color) {
                        Some(slot) => slot.1 |= 1 << r,
                        None => {
                            column[used] = (color, 1 << r);
                            used += 1;
                        }
                    }
                }
                debug_assert_eq!(column[..used].iter().fold(0, |all, slot| all | slot.1), full);
                for &(color, bits) in &column[..used] {
                    let runs = &mut self.runs[color as usize];
                    match runs.last_mut() {
                        Some(run) if run.bits == bits && (run.x + run.len) as usize == x => run.len += 1,
                        last => {
                            if last.is_none() {
                                self.present.push(color);
                            }
                            runs.push(Run { x: x as u32, len: 1, bits });
                        }
                    }
                }
            }

            for (n, &color) in self.present.iter().enumerate() {
                if n > 0 {
                    // Back to the left edge, to lay the next colour over the same rows.
                    out.push(b'$');
                }
                out.push(b'#');
                push_num(out, color as u32);
                let mut at = 0;
                for run in self.runs[color as usize].drain(..) {
                    if run.x > at {
                        push_sixels(out, 0, run.x - at);
                    }
                    push_sixels(out, run.bits, run.len);
                    at = run.x + run.len;
                }
            }

            y += rows;
            // No line feed after the last band: it would move the cursor one
            // row further than the image, and scroll a screen it ends on.
            if y < h {
                out.push(b'-');
            }
        }
        out.extend_from_slice(b"\x1b\\");
    }
}

/// Reduces an image to at most 256 colours.
///
/// Most pages have few colours in a tile, and those are kept exactly. When
/// there are more, colours are grouped by median cut, which keeps the
/// distinctions that cover the most pixels.
struct Quantizer {
    /// Open-addressed set of exact colours (colour + 1, 0 = empty) and their index.
    slots: Vec<u32>,
    slot_index: Vec<u8>,
    /// Histogram over 5-6-5 bit colours, for images with too many.
    count: Vec<u32>,
    sum: Vec<[u32; 3]>,
    lut: Vec<u8>,
    used: Vec<u16>,
}

const SLOTS: usize = 1024;
const BINS: usize = 1 << 16;

impl Default for Quantizer {
    fn default() -> Self {
        Quantizer {
            slots: vec![0; SLOTS],
            slot_index: vec![0; SLOTS],
            count: Vec::new(),
            sum: Vec::new(),
            lut: Vec::new(),
            used: Vec::new(),
        }
    }
}

#[inline]
fn bin_of(px: &[u8]) -> usize {
    ((px[0] as usize >> 3) << 11) | ((px[1] as usize >> 2) << 5) | (px[2] as usize >> 3)
}

impl Quantizer {
    fn quantize(&mut self, rgb: &[u8], index: &mut Vec<u8>, palette: &mut Vec<[u8; 3]>) {
        if !self.exact(rgb, index, palette) {
            self.reduced(rgb, index, palette);
        }
    }

    /// Every distinct colour gets its own palette entry. False if there are too many.
    fn exact(&mut self, rgb: &[u8], index: &mut Vec<u8>, palette: &mut Vec<[u8; 3]>) -> bool {
        self.slots.fill(0);
        index.clear();
        palette.clear();
        let mut last = (u32::MAX, 0u8);
        for px in rgb.chunks_exact(3) {
            let color = (px[0] as u32) << 16 | (px[1] as u32) << 8 | px[2] as u32;
            if color == last.0 {
                index.push(last.1);
                continue;
            }
            let mut slot = (color.wrapping_mul(0x9E37_79B1) >> 22) as usize;
            let found = loop {
                if self.slots[slot] == color + 1 {
                    break self.slot_index[slot];
                }
                if self.slots[slot] == 0 {
                    if palette.len() == MAX_COLORS {
                        return false;
                    }
                    self.slots[slot] = color + 1;
                    self.slot_index[slot] = palette.len() as u8;
                    palette.push([px[0], px[1], px[2]]);
                    break (palette.len() - 1) as u8;
                }
                slot = (slot + 1) % SLOTS;
            };
            last = (color, found);
            index.push(found);
        }
        true
    }

    /// Group the colours into 256 by median cut.
    fn reduced(&mut self, rgb: &[u8], index: &mut Vec<u8>, palette: &mut Vec<[u8; 3]>) {
        if self.count.is_empty() {
            self.count = vec![0; BINS];
            self.sum = vec![[0; 3]; BINS];
            self.lut = vec![0; BINS];
        }
        for &bin in &self.used {
            self.count[bin as usize] = 0;
            self.sum[bin as usize] = [0; 3];
        }
        self.used.clear();
        for px in rgb.chunks_exact(3) {
            let bin = bin_of(px);
            if self.count[bin] == 0 {
                self.used.push(bin as u16);
            }
            self.count[bin] += 1;
            let sum = &mut self.sum[bin];
            sum[0] += px[0] as u32;
            sum[1] += px[1] as u32;
            sum[2] += px[2] as u32;
        }

        // Each box is a range of `self.used`. Split the box that matters most
        // (many pixels spread over a wide range of one channel) at the median
        // of that channel, until there are enough boxes.
        let center = |bin: u16, channel: usize| -> u32 {
            let bin = bin as u32;
            match channel {
                0 => (bin >> 11) << 3,
                1 => ((bin >> 5) & 63) << 2,
                _ => (bin & 31) << 3,
            }
        };
        #[derive(Clone, Copy)]
        struct Cut {
            start: usize,
            end: usize,
            channel: usize,
            score: f64,
        }
        let measure = |used: &[u16], count: &[u32], start: usize, end: usize| -> Cut {
            let mut low = [u32::MAX; 3];
            let mut high = [0u32; 3];
            let mut pixels = 0u64;
            for &bin in &used[start..end] {
                pixels += count[bin as usize] as u64;
                for channel in 0..3 {
                    let value = center(bin, channel);
                    low[channel] = low[channel].min(value);
                    high[channel] = high[channel].max(value);
                }
            }
            let channel = (0..3).max_by_key(|&c| high[c] - low[c]).unwrap_or(0);
            let range = (high[channel] - low[channel]) as f64;
            let score = if end - start < 2 { 0.0 } else { range * (pixels as f64).sqrt() };
            Cut { start, end, channel, score }
        };

        let mut boxes = vec![measure(&self.used, &self.count, 0, self.used.len())];
        while boxes.len() < MAX_COLORS {
            let Some(pick) = (0..boxes.len())
                .filter(|&i| boxes[i].score > 0.0)
                .max_by(|&a, &b| boxes[a].score.total_cmp(&boxes[b].score))
            else {
                break;
            };
            let Cut { start, end, channel, .. } = boxes[pick];
            let count = &self.count;
            self.used[start..end].sort_unstable_by_key(|&bin| center(bin, channel));
            let total: u64 = self.used[start..end].iter().map(|&bin| count[bin as usize] as u64).sum();
            let mut before = 0u64;
            let mut middle = start + 1;
            for (i, &bin) in self.used[start..end].iter().enumerate() {
                before += count[bin as usize] as u64;
                if before * 2 >= total {
                    middle = (start + i + 1).clamp(start + 1, end - 1);
                    break;
                }
            }
            boxes[pick] = measure(&self.used, &self.count, start, middle);
            boxes.push(measure(&self.used, &self.count, middle, end));
        }

        palette.clear();
        for (i, cut) in boxes.iter().enumerate() {
            let mut sum = [0u64; 3];
            let mut pixels = 0u64;
            for &bin in &self.used[cut.start..cut.end] {
                pixels += self.count[bin as usize] as u64;
                for channel in 0..3 {
                    sum[channel] += self.sum[bin as usize][channel] as u64;
                }
                self.lut[bin as usize] = i as u8;
            }
            let pixels = pixels.max(1);
            palette.push([
                ((sum[0] + pixels / 2) / pixels) as u8,
                ((sum[1] + pixels / 2) / pixels) as u8,
                ((sum[2] + pixels / 2) / pixels) as u8,
            ]);
        }

        index.clear();
        index.extend(rgb.chunks_exact(3).map(|px| self.lut[bin_of(px)]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a terminal makes of a sixel image: its size, and for every pixel
    /// the colour painted there (`None` if the image never painted it).
    struct Decoded {
        w: usize,
        h: usize,
        pixels: Vec<Option<[u8; 3]>>,
        colors: usize,
    }

    fn decode(data: &[u8]) -> Decoded {
        assert!(data.starts_with(b"\x1bPq"), "not a sixel image");
        assert!(data.ends_with(b"\x1b\\"), "not terminated");
        let body = &data[3..data.len() - 2];
        let mut i = 0;
        let number = |i: &mut usize| {
            let mut n = 0usize;
            while *i < body.len() && body[*i].is_ascii_digit() {
                n = n * 10 + (body[*i] - b'0') as usize;
                *i += 1;
            }
            n
        };
        let (mut w, mut h) = (0, 0);
        if body.first() == Some(&b'"') {
            i = 1;
            let mut values = Vec::new();
            loop {
                values.push(number(&mut i));
                if body.get(i) == Some(&b';') { i += 1 } else { break }
            }
            assert_eq!(&values[..2], &[1, 1], "pixels must be square");
            (w, h) = (values[2], values[3]);
        }
        let mut pixels = vec![None; w * h];
        let mut palette: Vec<[u8; 3]> = Vec::new();
        let (mut x, mut y, mut current) = (0usize, 0usize, 0usize);
        while i < body.len() {
            match body[i] {
                b'#' => {
                    i += 1;
                    let n = number(&mut i);
                    if body.get(i) == Some(&b';') {
                        let mut values = Vec::new();
                        while body.get(i) == Some(&b';') {
                            i += 1;
                            values.push(number(&mut i));
                        }
                        assert_eq!(values[0], 2, "RGB colours only");
                        assert!(values[1..].iter().all(|&v| v <= 100));
                        if palette.len() <= n {
                            palette.resize(n + 1, [0; 3]);
                        }
                        let byte = |percent: usize| ((percent * 255 + 50) / 100) as u8;
                        palette[n] = [byte(values[1]), byte(values[2]), byte(values[3])];
                    } else {
                        current = n;
                    }
                }
                b'$' => {
                    x = 0;
                    i += 1;
                }
                b'-' => {
                    x = 0;
                    y += 6;
                    i += 1;
                }
                c => {
                    let (run, ch) = if c == b'!' {
                        i += 1;
                        let run = number(&mut i);
                        (run, body[i])
                    } else {
                        (1, c)
                    };
                    i += 1;
                    assert!((63..=126).contains(&ch), "unexpected byte {ch}");
                    let bits = ch - 63;
                    for _ in 0..run {
                        for r in 0..6 {
                            if bits & (1 << r) != 0 {
                                assert!(x < w && y + r < h, "painted outside the image at {x},{}", y + r);
                                assert!(pixels[(y + r) * w + x].is_none(), "pixel {x},{} painted twice", y + r);
                                pixels[(y + r) * w + x] = Some(palette[current]);
                            }
                        }
                        x += 1;
                    }
                }
            }
        }
        Decoded { w, h, pixels, colors: palette.len() }
    }

    /// Largest and mean difference between an image and what was decoded.
    fn difference(rgb: &[u8], decoded: &Decoded) -> (u32, f64) {
        let mut worst = 0;
        let mut total = 0u64;
        for (px, got) in rgb.chunks_exact(3).zip(&decoded.pixels) {
            let got = got.expect("every pixel is painted");
            for c in 0..3 {
                let d = (px[c] as i32 - got[c] as i32).unsigned_abs();
                worst = worst.max(d);
                total += d as u64;
            }
        }
        (worst, total as f64 / rgb.len() as f64)
    }

    #[test]
    fn a_page_with_few_colours_is_kept_exactly() {
        // White page, a dark line of "text", a light grey panel and a blue link:
        // colours that a coarse palette would merge (250 and 255 are one step apart).
        let (w, h) = (50, 20); // not a multiple of six rows
        let mut rgb = vec![255u8; w * h * 3];
        let mut put = |x: usize, y: usize, c: [u8; 3]| rgb[(y * w + x) * 3..][..3].copy_from_slice(&c);
        for x in 0..w {
            put(x, 3, [17, 17, 17]);
            for y in 10..19 {
                put(x, y, [250, 250, 250]);
            }
        }
        for x in 5..12 {
            put(x, 13, [0, 102, 204]);
            put(x, 19, [0, 102, 204]);
        }
        let mut out = Vec::new();
        Encoder::default().encode(&rgb, w, h, &mut out);
        let decoded = decode(&out);
        assert_eq!((decoded.w, decoded.h, decoded.colors), (w, h, 4));
        // Sixel colours are percentages, so a channel can be off by one step.
        let (worst, _) = difference(&rgb, &decoded);
        assert!(worst <= 2, "worst difference {worst}");
        // The grey panel is still distinct from the white page.
        assert_ne!(decoded.pixels[12 * w], decoded.pixels[0]);
        // The cursor must not be pushed past the image.
        assert!(!out.ends_with(b"-\x1b\\"));
        // Long runs are run-length encoded: this is small.
        assert!(out.len() < 400, "{} bytes", out.len());
    }

    #[test]
    fn a_photograph_is_reduced_to_256_colours() {
        // A smooth two-way gradient with some noise: tens of thousands of colours.
        let (w, h) = (160, 97);
        let mut rgb = Vec::with_capacity(w * h * 3);
        let mut seed = 12345u32;
        for y in 0..h {
            for x in 0..w {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = (seed >> 28) as usize;
                rgb.push((x * 255 / w + noise).min(255) as u8);
                rgb.push((y * 255 / h + noise).min(255) as u8);
                rgb.push(((x + y) * 255 / (w + h)) as u8);
            }
        }
        let mut encoder = Encoder::default();
        let mut out = Vec::new();
        encoder.encode(&rgb, w, h, &mut out);
        let decoded = decode(&out);
        assert_eq!((decoded.w, decoded.h), (w, h));
        assert_eq!(decoded.colors, 256);
        let (worst, mean) = difference(&rgb, &decoded);
        assert!(mean < 6.0 && worst < 48, "mean {mean:.1}, worst {worst}");

        // The encoder is reused for the next image, of another size, without leftovers.
        let flat = vec![200u8; 30 * 7 * 3];
        out.clear();
        encoder.encode(&flat, 30, 7, &mut out);
        let decoded = decode(&out);
        assert_eq!((decoded.w, decoded.h, decoded.colors), (30, 7, 1));
        assert!(difference(&flat, &decoded).0 <= 2);
        assert_eq!(out, b"\x1bPq\"1;1;30;7#0;2;78;78;78#0!30~-#0!30@\x1b\\");
    }

    /// Not a test: prints where the time goes. `cargo test --release bench -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench() {
        let (w, h) = (640, 272);
        let mut seed = 7u32;
        let mut next = move || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed >> 8
        };
        // Text: white, with antialiased dark and blue strokes on a fifth of the pixels.
        let mut text = vec![255u8; w * h * 3];
        for px in text.chunks_exact_mut(3) {
            let r = next();
            if r % 5 == 0 {
                let shade = (r >> 4) as u8;
                let color = if r % 3 == 0 { [shade / 2, shade / 2 + 60, 255 - shade / 4] } else { [shade; 3] };
                px.copy_from_slice(&color);
            }
        }
        // Photograph: every pixel different.
        let photo: Vec<u8> = (0..w * h * 3).map(|i| ((i / 3 % w) as u32 * 255 / w as u32 + next() % 40) as u8).collect();
        for (name, rgb) in [("text", &text), ("photo", &photo)] {
            let mut encoder = Encoder::default();
            let mut out = Vec::new();
            let t = std::time::Instant::now();
            for _ in 0..10 {
                encoder.quantizer.quantize(rgb, &mut encoder.index, &mut encoder.palette);
            }
            let quantize = t.elapsed() / 10;
            let t = std::time::Instant::now();
            for _ in 0..10 {
                out.clear();
                encoder.encode(rgb, w, h, &mut out);
            }
            let all = t.elapsed() / 10;
            println!("{name}: quantize {quantize:?}, whole encode {all:?}, {} colours, {} bytes", encoder.palette.len(), out.len());
        }
    }

    #[test]
    fn paints_only_the_tiles_that_changed_each_at_its_cell() {
        // 50x9 cells of 4x6 pixels: tiles of 40 and 10 columns, 8 rows and 1 row.
        let area = Area { col: 0, row: 1, cols: 50, rows: 9 };
        let mut painter = SixelPainter::new((4, 6));
        assert_eq!(painter.frame_size(area), (200, 54));
        let mut px = vec![255u8; 200 * 54 * 4];
        let mut out = Vec::new();
        painter.paint(&Frame { rgba: &px, w: 200, h: 54, text: None }, area, &mut out);
        let text = String::from_utf8_lossy(&out).into_owned();
        let starts: Vec<&str> = text.split("\x1bPq").map(|part| part.rsplit('\x1b').next().unwrap()).collect();
        // Cursor positions (1-based row;column) that precede each image.
        assert_eq!(&starts[..4], &["[2;1H", "[2;41H", "[10;1H", "[10;41H"]);
        assert_eq!(text.matches("\x1bPq").count(), 4);
        assert!(text.contains("\"1;1;160;48") && text.contains("\"1;1;40;6"));

        // One pixel changes in the top right tile: only that tile is sent again.
        px[(3 * 200 + 190) * 4..][..3].copy_from_slice(&[0, 0, 0]);
        out.clear();
        painter.paint(&Frame { rgba: &px, w: 200, h: 54, text: None }, area, &mut out);
        assert!(out.starts_with(b"\x1b[2;41H\x1bPq\"1;1;40;48"));
        assert_eq!(out.windows(3).filter(|w| *w == b"\x1bPq").count(), 1);
        let image = &out[b"\x1b[2;41H".len()..];
        let decoded = decode(image);
        assert_eq!(decoded.pixels[3 * 40 + 30], Some([0, 0, 0]));
        assert_eq!(decoded.pixels[0], Some([255, 255, 255]));
    }
}
