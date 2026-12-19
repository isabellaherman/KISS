//! Splits the page frame into tiles of whole cells and reports which changed.
//!
//! Pixel protocols have no reliable cross-terminal "update this rectangle", so
//! each tile is its own image; a changed tile is simply retransmitted.

use super::{Area, Frame, over_white};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tile {
    /// Stable index of the tile in the grid (row-major).
    pub index: usize,
    /// Cell position on screen (zero-based, absolute) and size in cells.
    pub col: u16,
    pub row: u16,
    pub cols: u16,
    pub rows: u16,
    /// Pixel rectangle inside the frame.
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
}

#[derive(Default)]
pub struct Tiles {
    prev: Vec<u8>,
    key: (usize, usize, Area),
}

impl Tiles {
    /// True when the grid changed shape since the last call (old images are stale).
    pub fn reshaped(&self, frame: &Frame, area: Area) -> bool {
        self.key != (frame.w, frame.h, area)
    }

    /// Tiles whose pixels differ from the previous frame. Remembers `frame`.
    pub fn dirty(&mut self, frame: &Frame, area: Area, tile_cells: (u16, u16)) -> Vec<Tile> {
        let mut out = Vec::new();
        if area.cols == 0 || area.rows == 0 || frame.w == 0 || frame.h == 0 {
            return out;
        }
        let key = (frame.w, frame.h, area);
        let all = self.key != key || self.prev.len() != frame.rgba.len();
        self.key = key;

        // Pixels per cell (frames are always whole cells).
        let (cw, ch) = (frame.w / area.cols as usize, frame.h / area.rows as usize);
        let (tc, tr) = (tile_cells.0.max(1), tile_cells.1.max(1));
        let stride = frame.w * 4;
        let mut index = 0;
        let mut row = 0;
        while row < area.rows {
            let rows = tr.min(area.rows - row);
            let mut col = 0;
            while col < area.cols {
                let cols = tc.min(area.cols - col);
                let tile = Tile {
                    index,
                    col: area.col + col,
                    row: area.row + row,
                    cols,
                    rows,
                    x: col as usize * cw,
                    y: row as usize * ch,
                    w: cols as usize * cw,
                    h: rows as usize * ch,
                };
                let changed = all
                    || (tile.y..tile.y + tile.h).any(|y| {
                        let a = y * stride + tile.x * 4;
                        let b = a + tile.w * 4;
                        frame.rgba[a..b] != self.prev[a..b]
                    });
                if changed {
                    out.push(tile);
                }
                index += 1;
                col += cols;
            }
            row += rows;
        }

        if !out.is_empty() {
            self.prev.clear();
            self.prev.extend_from_slice(frame.rgba);
        }
        out
    }
}

/// Copy a tile out of the frame as opaque RGB (composited over white).
pub fn tile_rgb(frame: &Frame, tile: &Tile, out: &mut Vec<u8>) {
    out.clear();
    out.reserve(tile.w * tile.h * 3);
    let stride = frame.w * 4;
    for y in tile.y..tile.y + tile.h {
        let row = &frame.rgba[y * stride + tile.x * 4..y * stride + (tile.x + tile.w) * 4];
        for px in row.chunks_exact(4) {
            out.extend_from_slice(&over_white(px));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Area = Area { col: 0, row: 1, cols: 10, rows: 4 };

    fn blank() -> Vec<u8> {
        // 10x4 cells at 2x3 px per cell.
        vec![255u8; 20 * 12 * 4]
    }

    #[test]
    fn first_frame_is_all_dirty_and_covers_the_area() {
        let px = blank();
        let mut tiles = Tiles::default();
        let d = tiles.dirty(&Frame { rgba: &px, w: 20, h: 12, text: None }, AREA, (4, 2));
        // 10 cols / 4 = 3 tiles wide (4,4,2); 4 rows / 2 = 2 tiles tall.
        assert_eq!(d.len(), 6);
        assert_eq!(d[2], Tile { index: 2, col: 8, row: 1, cols: 2, rows: 2, x: 16, y: 0, w: 4, h: 6 });
        assert_eq!(d[5].row, 3);
        let cells: u32 = d.iter().map(|t| t.cols as u32 * t.rows as u32).sum();
        assert_eq!(cells, 40);
    }

    #[test]
    fn only_the_touched_tile_is_dirty() {
        let mut px = blank();
        let mut tiles = Tiles::default();
        tiles.dirty(&Frame { rgba: &px, w: 20, h: 12, text: None }, AREA, (4, 2));
        assert!(tiles.dirty(&Frame { rgba: &px, w: 20, h: 12, text: None }, AREA, (4, 2)).is_empty());
        // Pixel (17, 7) is in the last column tile of the second tile row.
        px[(7 * 20 + 17) * 4] = 0;
        let d = tiles.dirty(&Frame { rgba: &px, w: 20, h: 12, text: None }, AREA, (4, 2));
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].index, 5);
    }

    #[test]
    fn tile_rgb_composites_over_white() {
        let mut px = vec![0u8; 20 * 12 * 4];
        px[0..4].copy_from_slice(&[10, 20, 30, 255]);
        let frame = Frame { rgba: &px, w: 20, h: 12, text: None };
        let tile = Tile { index: 0, col: 0, row: 0, cols: 1, rows: 1, x: 0, y: 0, w: 2, h: 3 };
        let mut rgb = Vec::new();
        tile_rgb(&frame, &tile, &mut rgb);
        assert_eq!(rgb.len(), 2 * 3 * 3);
        assert_eq!(&rgb[0..6], &[10, 20, 30, 255, 255, 255]);
    }
}
