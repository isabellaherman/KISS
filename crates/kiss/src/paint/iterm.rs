//! iTerm2 inline-image painter (OSC 1337 File=...), also understood by WezTerm.
//!
//! The protocol only takes whole image files, so each changed tile is sent as
//! a small PNG. Used when the kitty protocol is not available in iTerm2.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;

use super::tiles::{Tiles, tile_rgb};
use super::{Area, Frame, Painter, push_goto, push_num};

const TILE: (u16, u16) = (40, 8);

pub struct ItermPainter {
    cell: (u16, u16),
    tiles: Tiles,
    rgb: Vec<u8>,
    png: Vec<u8>,
    b64: String,
}

impl ItermPainter {
    pub fn new(cell: (u16, u16)) -> Self {
        Self { cell, tiles: Tiles::default(), rgb: Vec::new(), png: Vec::new(), b64: String::new() }
    }
}

fn encode_png(rgb: &[u8], w: u32, h: u32, out: &mut Vec<u8>) {
    out.clear();
    let mut enc = png::Encoder::new(&mut *out, w, h);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    if let Ok(mut writer) = enc.write_header() {
        let _ = writer.write_image_data(rgb);
    }
}

impl Painter for ItermPainter {
    fn frame_size(&self, area: Area) -> (u32, u32) {
        (area.cols as u32 * self.cell.0 as u32, area.rows as u32 * self.cell.1 as u32)
    }

    fn paint(&mut self, frame: &Frame, area: Area, out: &mut Vec<u8>) {
        for tile in self.tiles.dirty(frame, area, TILE) {
            tile_rgb(frame, &tile, &mut self.rgb);
            encode_png(&self.rgb, tile.w as u32, tile.h as u32, &mut self.png);
            self.b64.clear();
            B64.encode_string(&self.png, &mut self.b64);

            push_goto(out, tile.row, tile.col);
            out.extend_from_slice(b"\x1b]1337;File=inline=1;preserveAspectRatio=0;doNotMoveCursor=1;size=");
            push_num(out, self.png.len() as u32);
            out.extend_from_slice(b";width=");
            push_num(out, tile.cols as u32);
            out.extend_from_slice(b";height=");
            push_num(out, tile.rows as u32);
            out.push(b':');
            out.extend_from_slice(self.b64.as_bytes());
            out.push(0x07);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_one_decodable_png_per_tile() {
        let area = Area { col: 0, row: 1, cols: 50, rows: 8 };
        let mut painter = ItermPainter::new((2, 4));
        let mut px = vec![255u8; 100 * 32 * 4];
        px[0..4].copy_from_slice(&[1, 2, 3, 255]);
        let mut out = Vec::new();
        painter.paint(&Frame { rgba: &px, w: 100, h: 32, text: None }, area, &mut out);
        let text = String::from_utf8_lossy(&out);
        let images: Vec<&str> = text.split("\x1b]1337;File=").skip(1).collect();
        assert_eq!(images.len(), 2);
        assert!(images[0].contains("width=40;height=8:"));
        assert!(images[1].contains("width=10;height=8:"));

        let b64 = images[0].split(':').nth(1).unwrap().trim_end_matches('\x07');
        let b64 = b64.split('\x07').next().unwrap();
        let bytes = B64.decode(b64).unwrap();
        let mut reader = png::Decoder::new(std::io::Cursor::new(bytes)).read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert_eq!((info.width, info.height), (80, 32));
        assert_eq!(&buf[0..3], &[1, 2, 3]);
    }
}
