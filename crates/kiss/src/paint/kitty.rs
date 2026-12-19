//! Kitty graphics protocol painter: real pixels, changed tiles only, zlib-compressed.
//!
//! Supported by kitty, Ghostty, iTerm2 3.6+, and (partially) WezTerm/Konsole.

use std::io::Write;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use flate2::Compression;
use flate2::write::ZlibEncoder;

use super::tiles::{Tiles, tile_rgb};
use super::{Area, Frame, Painter, push_goto, push_num};

/// Tile size in cells. Small enough that a blinking caret or hover repaints
/// little; large enough that a full repaint is only a few dozen images.
const TILE: (u16, u16) = (40, 8);
/// Maximum base64 payload per escape sequence, per the protocol.
const CHUNK: usize = 4096;

pub struct KittyPainter {
    cell: (u16, u16),
    tiles: Tiles,
    rgb: Vec<u8>,
    zbuf: Vec<u8>,
    b64: String,
}

impl KittyPainter {
    pub fn new(cell: (u16, u16)) -> Self {
        Self { cell, tiles: Tiles::default(), rgb: Vec::new(), zbuf: Vec::new(), b64: String::new() }
    }
}

impl Painter for KittyPainter {
    fn frame_size(&self, area: Area) -> (u32, u32) {
        (area.cols as u32 * self.cell.0 as u32, area.rows as u32 * self.cell.1 as u32)
    }

    fn paint(&mut self, frame: &Frame, area: Area, out: &mut Vec<u8>) {
        if self.tiles.reshaped(frame, area) {
            // The grid changed: drop every image so no stale tile lingers.
            out.extend_from_slice(b"\x1b_Ga=d,d=A,q=2\x1b\\");
        }
        for tile in self.tiles.dirty(frame, area, TILE) {
            tile_rgb(frame, &tile, &mut self.rgb);

            self.zbuf.clear();
            let mut enc = ZlibEncoder::new(std::mem::take(&mut self.zbuf), Compression::fast());
            let _ = enc.write_all(&self.rgb);
            self.zbuf = enc.finish().unwrap_or_default();

            self.b64.clear();
            B64.encode_string(&self.zbuf, &mut self.b64);

            push_goto(out, tile.row, tile.col);
            let mut chunks = self.b64.as_bytes().chunks(CHUNK).peekable();
            let mut first = true;
            while let Some(chunk) = chunks.next() {
                let more = chunks.peek().is_some();
                out.extend_from_slice(b"\x1b_G");
                if first {
                    // a=T: transmit and display. Reusing the image id replaces the
                    // old tile. c/r pin the image to its cells; C=1 leaves the
                    // cursor alone; q=2 silences replies.
                    out.extend_from_slice(b"a=T,q=2,f=24,o=z,C=1,p=1,i=");
                    push_num(out, tile.index as u32 + 1);
                    out.extend_from_slice(b",s=");
                    push_num(out, tile.w as u32);
                    out.extend_from_slice(b",v=");
                    push_num(out, tile.h as u32);
                    out.extend_from_slice(b",c=");
                    push_num(out, tile.cols as u32);
                    out.extend_from_slice(b",r=");
                    push_num(out, tile.rows as u32);
                    out.push(b',');
                    first = false;
                }
                out.extend_from_slice(if more { b"m=1;" } else { b"m=0;" });
                out.extend_from_slice(chunk);
                out.extend_from_slice(b"\x1b\\");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    /// Minimal decoder for what we emit: returns (keys of first chunk, decoded RGB) per image.
    fn decode(out: &[u8]) -> Vec<(String, Vec<u8>)> {
        let text = String::from_utf8_lossy(out);
        let mut images: Vec<(String, String)> = Vec::new();
        for part in text.split("\x1b_G").skip(1) {
            let body = part.split("\x1b\\").next().unwrap();
            let (keys, data) = body.split_once(';').unwrap_or((body, ""));
            if keys.starts_with("a=d") {
                continue;
            }
            if keys.contains("a=T") {
                images.push((keys.to_string(), data.to_string()));
            } else {
                images.last_mut().unwrap().1.push_str(data);
            }
        }
        images
            .into_iter()
            .map(|(keys, data)| {
                let z = B64.decode(data).unwrap();
                let mut rgb = Vec::new();
                flate2::read::ZlibDecoder::new(&z[..]).read_to_end(&mut rgb).unwrap();
                (keys, rgb)
            })
            .collect()
    }

    #[test]
    fn round_trips_pixels_and_places_tiles() {
        // 50x10 cells at 4x8 px -> 200x80 px; tiles of 40x8 cells -> 2x2 tiles.
        let area = Area { col: 0, row: 1, cols: 50, rows: 10 };
        let mut painter = KittyPainter::new((4, 8));
        assert_eq!(painter.frame_size(area), (200, 80));
        let mut px = vec![0u8; 200 * 80 * 4];
        for (i, p) in px.chunks_exact_mut(4).enumerate() {
            p.copy_from_slice(&[(i % 251) as u8, (i % 7) as u8, 9, 255]);
        }
        let mut out = Vec::new();
        painter.paint(&Frame { rgba: &px, w: 200, h: 80, text: None }, area, &mut out);

        let images = decode(&out);
        assert_eq!(images.len(), 4);
        assert!(images[0].0.contains("i=1,s=160,v=64,c=40,r=8"), "{}", images[0].0);
        assert!(images[3].0.contains("i=4,s=40,v=16,c=10,r=2"), "{}", images[3].0);
        // First tile's pixels come back exactly.
        assert_eq!(images[0].1.len(), 160 * 64 * 3);
        assert_eq!(&images[0].1[0..3], &[0, 0, 9]);
        assert_eq!(&images[0].1[3..6], &[1, 1, 9]);
        // Tiles are positioned at their cells (rows are 1-based on the wire, area starts at row 1).
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("\x1b[2;1H") && text.contains("\x1b[2;41H") && text.contains("\x1b[10;41H"));
    }

    #[test]
    fn large_tiles_are_chunked() {
        let area = Area { col: 0, row: 0, cols: 40, rows: 8 };
        let mut painter = KittyPainter::new((8, 16));
        // Noise does not compress, forcing several chunks.
        let mut px = vec![255u8; 320 * 128 * 4];
        let mut s = 12345u32;
        for p in px.chunks_exact_mut(4) {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            p[0] = (s >> 24) as u8;
            p[1] = (s >> 16) as u8;
            p[2] = (s >> 8) as u8;
        }
        let mut out = Vec::new();
        painter.paint(&Frame { rgba: &px, w: 320, h: 128, text: None }, area, &mut out);
        let text = String::from_utf8_lossy(&out);
        assert!(text.matches("m=1;").count() > 1);
        assert_eq!(text.matches("m=0;").count(), 1);
        for part in text.split("\x1b_G").skip(1) {
            let body = part.split("\x1b\\").next().unwrap();
            let data = body.split_once(';').map(|x| x.1).unwrap_or("");
            assert!(data.len() <= CHUNK);
        }
        let images = decode(&out);
        assert_eq!(images[0].1.len(), 320 * 128 * 3);
    }

    #[test]
    fn identical_frame_sends_nothing() {
        let area = Area { col: 0, row: 0, cols: 10, rows: 2 };
        let mut painter = KittyPainter::new((2, 4));
        let px = vec![200u8; 20 * 8 * 4];
        let mut out = Vec::new();
        painter.paint(&Frame { rgba: &px, w: 20, h: 8, text: None }, area, &mut out);
        out.clear();
        painter.paint(&Frame { rgba: &px, w: 20, h: 8, text: None }, area, &mut out);
        assert!(out.is_empty());
    }
}
