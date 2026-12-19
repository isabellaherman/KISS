//! Native terminal text.
//!
//! In block mode a 16px letter is four pixels tall: unreadable. So the page's
//! glyphs are taken out of the paint stream here and handed to the painter as
//! characters on the terminal's own cell grid, the same idea Carbonyl applies
//! inside Skia. Everything else (boxes, images, borders) still goes to the
//! rasteriser.

use std::any::Any;
use std::collections::HashMap;
use std::sync::Arc;

use anyrender::{
    AntiAliasing, BoxShadowKind, Filter, Glyph, GlyphPixelSnap, MaskMode, NonUniformRoundedRect, NormalizedCoord,
    Paint, PaintRef, PaintScene, RegisterResourceError, RenderContext, ResourceId,
};
use kurbo::{Affine, Point, Rect, Shape, Stroke, Vec2};
use peniko::{BlendMode, Color, Fill, FontData, StyleRef};
use skrifa::MetadataProvider;
use unicode_width::UnicodeWidthChar;

use crate::paint::{TextCell, TextGrid};

/// Advance of the bundled monospace font, in em. The stylesheet below sizes
/// text so that one advance is exactly one terminal cell.
const MONO_ADVANCE: f32 = 1233.0 / 2048.0;
/// Where the baseline sits inside a line box, as a fraction of its height.
const BASELINE: f64 = 0.79;
/// Lines whose baselines are closer than this (in rows) share a terminal row.
const ROW_SNAP: f64 = 0.45;
/// Columns are rounded slightly off the half, which is exactly where centred
/// text tends to land.
const COL_BIAS: f64 = 0.52;

/// The user-agent rules that put all text on the cell grid: one font, one
/// size, one line height. `cell_w` and `cell_h` are CSS pixels per cell.
pub fn stylesheet(cell_w: f32, cell_h: f32) -> String {
    format!(
        "*, ::before, ::after, ::marker, ::placeholder {{\
         font-family: \"DejaVu Sans Mono\", monospace !important;\
         font-size: {:.4}px !important;\
         line-height: {:.4}px !important;\
         letter-spacing: 0 !important;\
         word-spacing: 0 !important;\
         font-style: normal !important;\
         font-variant-ligatures: none !important;\
         text-shadow: none !important;\
         }}",
        cell_w / MONO_ADVANCE,
        cell_h
    )
}

struct FontInfo {
    /// Character for each glyph id (`'\0'` when the font does not say).
    chars: Vec<char>,
    bold: bool,
}

/// Glyph-to-character tables, built once per font.
#[derive(Default)]
pub struct GlyphChars {
    fonts: HashMap<(u64, u32), Arc<FontInfo>>,
}

/// Characters that must never be written to a terminal, or that only make
/// sense in the font that defined them (icon fonts live in the private use area).
fn printable(c: char) -> bool {
    !c.is_control() && !matches!(c as u32, 0xE000..=0xF8FF | 0xF0000..=0x10FFFF | 0xFFF0..=0xFFFF | 0x200B..=0x200F | 0x2028..=0x202F | 0x2060..=0x206F | 0xFE00..=0xFE0F)
}

impl GlyphChars {
    fn get(&mut self, font: &FontData) -> Arc<FontInfo> {
        self.fonts
            .entry((font.data.id(), font.index))
            .or_insert_with(|| {
                let mut info = FontInfo { chars: Vec::new(), bold: false };
                if let Ok(face) = skrifa::FontRef::from_index(font.data.data(), font.index) {
                    info.bold = face.attributes().weight.value() >= 600.0;
                    for (codepoint, glyph) in face.charmap().mappings() {
                        let Some(c) = char::from_u32(codepoint).filter(|c| printable(*c)) else { continue };
                        let id = glyph.to_u32() as usize;
                        if id == 0 || id > 0xFFFF {
                            continue;
                        }
                        if info.chars.len() <= id {
                            info.chars.resize(id + 1, '\0');
                        }
                        // Several characters can share a glyph (space and
                        // no-break space): keep the plainest one.
                        let slot = &mut info.chars[id];
                        if *slot == '\0' || c < *slot {
                            *slot = c;
                        }
                    }
                }
                Arc::new(info)
            })
            .clone()
    }
}

struct Layer {
    clip: Rect,
    alpha: f32,
    /// Text in here is decoration (a blurred shadow): neither drawn nor kept.
    muted: bool,
}

/// A paint scene that forwards everything to `inner` except glyphs, which it
/// records into `grid`.
pub struct TextScene<'a, S: PaintScene> {
    inner: &'a mut S,
    grid: &'a mut TextGrid,
    fonts: &'a mut GlyphChars,
    layers: Vec<Layer>,
    bounds: Rect,
    /// Vertical nudge (in rows) of each block of text, keyed by its transform,
    /// so every line of a block moves together.
    shifts: HashMap<[u64; 6], f64>,
    /// The exact vertical position of the first line that landed on each row.
    anchors: Vec<Option<f64>>,
    /// The line being drawn: where it starts and which column that is.
    line: Option<Line>,
}

#[derive(Clone, Copy)]
struct Line {
    key: [u64; 6],
    y: f64,
    x: f64,
    col: isize,
}

impl<'a, S: PaintScene> TextScene<'a, S> {
    pub fn new(inner: &'a mut S, grid: &'a mut TextGrid, fonts: &'a mut GlyphChars) -> Self {
        let bounds =
            Rect::new(0.0, 0.0, (grid.cols as u32 * grid.cell.0) as f64, (grid.rows as u32 * grid.cell.1) as f64);
        let anchors = vec![None; grid.rows];
        Self { inner, grid, fonts, layers: Vec::new(), bounds, shifts: HashMap::new(), anchors, line: None }
    }

    fn clip(&self) -> Rect {
        self.layers.last().map_or(self.bounds, |l| l.clip)
    }

    fn alpha(&self) -> f32 {
        self.layers.last().map_or(1.0, |l| l.alpha)
    }

    fn muted(&self) -> bool {
        self.layers.last().is_some_and(|l| l.muted)
    }

    fn push(&mut self, transform: Affine, clip: &impl Shape, alpha: f32, muted: bool) {
        let clip = transform.transform_rect_bbox(clip.bounding_box()).intersect(self.clip());
        let layer = Layer { clip, alpha: self.alpha() * alpha, muted: self.muted() || muted };
        self.layers.push(layer);
    }

    /// How far to nudge a block of text so that its lines share rows with
    /// text already placed next to it (a table cell aligned a few pixels
    /// lower than its neighbour would otherwise drop to the next row).
    fn shift_for(&mut self, key: [u64; 6], position: f64, cols: impl Iterator<Item = isize>) -> f64 {
        if let Some(shift) = self.shifts.get(&key) {
            return *shift;
        }
        let natural = position.round();
        let mut shift = 0.0;
        for row in [natural - 1.0, natural, natural + 1.0] {
            let anchor = (row >= 0.0).then(|| self.anchors.get(row as usize).copied().flatten()).flatten();
            if let Some(anchor) = anchor.filter(|a| (a - position).abs() < ROW_SNAP && a.round() != natural) {
                // Only move onto that row if this text would not land on other text.
                let row = anchor.round() as usize;
                let free = cols.take(400).all(|col| col < 0 || self.grid.get(col as usize, row).ch == '\0');
                if free {
                    shift = anchor - position;
                }
                break;
            }
        }
        self.shifts.insert(key, shift);
        shift
    }

    /// Something opaque was painted: text underneath it is no longer visible.
    fn occlude(&mut self, style: Fill, transform: Affine, shape: &impl Shape) {
        if self.grid.count == 0 {
            return;
        }
        let (cw, ch) = (self.grid.cell.0 as f64, self.grid.cell.1 as f64);
        let area = transform.transform_rect_bbox(shape.bounding_box()).intersect(self.clip());
        // Thin shapes are underlines, carets and borders, not covers.
        if area.width() < cw * 0.5 || area.height() < ch * 0.5 {
            return;
        }
        let inverse = transform.inverse();
        let col0 = (area.x0 / cw - 0.5).ceil().max(0.0) as usize;
        let row0 = (area.y0 / ch - 0.5).ceil().max(0.0) as usize;
        let col1 = ((area.x1 / cw - 0.5).floor() as isize).min(self.grid.cols as isize - 1);
        let row1 = ((area.y1 / ch - 0.5).floor() as isize).min(self.grid.rows as isize - 1);
        for row in row0 as isize..=row1 {
            for col in col0 as isize..=col1 {
                let (col, row) = (col as usize, row as usize);
                if self.grid.get(col, row).ch == '\0' {
                    continue;
                }
                let centre = inverse * Point::new((col as f64 + 0.5) * cw, (row as f64 + 0.5) * ch);
                let winding = shape.winding(centre);
                let inside = match style {
                    Fill::NonZero => winding != 0,
                    Fill::EvenOdd => winding % 2 != 0,
                };
                if inside {
                    self.grid.set(col, row, TextCell::default());
                }
            }
        }
    }
}

fn covers(paint: &PaintRef<'_>) -> bool {
    match paint {
        Paint::Solid(color) => color.components[3] >= 0.5,
        Paint::Gradient(_) | Paint::Image(_) | Paint::Resource(_) => true,
        _ => false,
    }
}

impl<S: PaintScene> RenderContext for TextScene<'_, S> {
    fn try_register_custom_resource(&mut self, resource: Box<dyn Any>) -> Result<ResourceId, RegisterResourceError> {
        self.inner.try_register_custom_resource(resource)
    }

    fn unregister_resource(&mut self, resource_id: ResourceId) {
        self.inner.unregister_resource(resource_id)
    }

    fn renderer_specific_context(&self) -> Option<Box<dyn Any>> {
        self.inner.renderer_specific_context()
    }
}

impl<S: PaintScene> PaintScene for TextScene<'_, S> {
    fn reset(&mut self) {
        self.layers.clear();
        self.inner.reset();
    }

    fn push_layer(
        &mut self,
        fill: Fill,
        blend: impl Into<BlendMode>,
        alpha: f32,
        transform: Affine,
        clip: &impl Shape,
        filter: Option<Arc<Filter>>,
        backdrop_filter: Option<Arc<Filter>>,
    ) {
        self.push(transform, clip, alpha, filter.is_some());
        self.inner.push_layer(fill, blend, alpha, transform, clip, filter, backdrop_filter);
    }

    fn push_clip_layer(&mut self, fill: Fill, transform: Affine, clip: &impl Shape) {
        self.push(transform, clip, 1.0, false);
        self.inner.push_clip_layer(fill, transform, clip);
    }

    fn push_mask_layer(&mut self, fill: Fill, mode: MaskMode, transform: Affine, clip: &impl Shape) {
        self.push(transform, clip, 1.0, false);
        self.inner.push_mask_layer(fill, mode, transform, clip);
    }

    fn pop_layer(&mut self) {
        self.layers.pop();
        self.inner.pop_layer();
    }

    fn stroke<'a>(
        &mut self,
        style: &Stroke,
        transform: Affine,
        brush: impl Into<PaintRef<'a>>,
        brush_transform: Option<Affine>,
        shape: &impl Shape,
        anti_aliasing: AntiAliasing,
    ) {
        self.inner.stroke(style, transform, brush, brush_transform, shape, anti_aliasing);
    }

    fn fill<'a>(
        &mut self,
        style: Fill,
        transform: Affine,
        brush: impl Into<PaintRef<'a>>,
        brush_transform: Option<Affine>,
        shape: &impl Shape,
        anti_aliasing: AntiAliasing,
    ) {
        let brush: PaintRef<'a> = brush.into();
        if covers(&brush) && self.alpha() >= 0.5 && !self.muted() {
            self.occlude(style, transform, shape);
        }
        self.inner.fill(style, transform, brush, brush_transform, shape, anti_aliasing);
    }

    fn draw_glyphs<'a, 's: 'a>(
        &'s mut self,
        font: &'a FontData,
        _font_size: f32,
        _pixel_snap: GlyphPixelSnap,
        _normalized_coords: &'a [NormalizedCoord],
        _embolden: Vec2,
        _style: impl Into<StyleRef<'a>>,
        brush: impl Into<PaintRef<'a>>,
        brush_alpha: f32,
        transform: Affine,
        _glyph_transform: Option<Affine>,
        glyphs: impl Iterator<Item = Glyph> + Clone,
        _anti_aliasing: AntiAliasing,
    ) {
        if self.muted() {
            return;
        }
        let rgba = match brush.into() {
            Paint::Solid(color) => color.to_rgba8(),
            _ => Color::BLACK.to_rgba8(),
        };
        let alpha = (rgba.a as f32 * brush_alpha * self.alpha()).round().clamp(0.0, 255.0) as u8;
        if alpha < 16 {
            return;
        }
        let info = self.fonts.get(font);
        let (cw, ch) = (self.grid.cell.0 as f64, self.grid.cell.1 as f64);
        let clip = self.clip();
        let key = transform.as_coeffs().map(f64::to_bits);
        let place = |glyph: &Glyph| {
            let origin = transform * Point::new(glyph.x as f64, glyph.y as f64);
            (origin.x / cw, origin.y / ch - BASELINE)
        };
        let known = |glyph: &Glyph| info.chars.get(glyph.id as usize).is_some_and(|c| *c != '\0' && !c.is_whitespace());
        let Some(first) = glyphs.clone().find(known) else { return };
        let (first_x, first_y) = place(&first);
        // Columns are counted from the start of the line, so one rounding
        // decision holds for every run on it: the advance is never exactly one
        // cell (CSS lengths are quantised), and runs rounded on their own
        // would overlap or drift apart by a cell.
        let (ref_x, ref_col) = match self.line {
            Some(line) if line.key == key && (line.y - first_y).abs() < 0.5 => (line.x, line.col),
            _ => (first_x, (first_x + COL_BIAS).floor() as isize),
        };
        self.line = Some(Line { key, y: first_y, x: ref_x, col: ref_col });
        let run_cols = glyphs.clone().filter(known).map(|g| ref_col + (place(&g).0 - ref_x).round() as isize);
        let shift = self.shift_for(key, first_y, run_cols);
        let first_row = (first_y + shift).round();
        if first_row >= 0.0 {
            if let Some(slot @ None) = self.anchors.get_mut(first_row as usize) {
                *slot = Some(first_y + shift);
            }
        }

        // Wide characters take two cells in a terminal but less than two
        // advances on the page: never let a run write over itself.
        let mut next_free: Option<(isize, isize)> = None;
        for glyph in glyphs {
            if !known(&glyph) {
                continue;
            }
            let c = info.chars[glyph.id as usize];
            let width = c.width().unwrap_or(0) as isize;
            if width == 0 {
                continue; // combining marks have no cell of their own
            }
            let (x, y) = place(&glyph);
            let row = (y + shift).round() as isize;
            let mut col = ref_col + (x - ref_x).round() as isize;
            if let Some((free_row, free_col)) = next_free {
                if free_row == row && col < free_col && free_col - col <= 4 {
                    col = free_col;
                }
            }
            next_free = Some((row, col + width));
            let centre = Point::new((col as f64 + 0.5) * cw, (row as f64 + 0.5) * ch);
            if row < 0 || col < 0 || !clip.contains(centre) {
                continue;
            }
            let (col, row) = (col as usize, row as usize);
            if width == 2 {
                if col + 1 >= self.grid.cols {
                    continue;
                }
                self.grid.set(col + 1, row, TextCell::default());
            }
            self.grid.set(col, row, TextCell { ch: c, color: [rgba.r, rgba.g, rgba.b, alpha], bold: info.bold });
        }
    }

    fn draw_box_shadow(
        &mut self,
        transform: Affine,
        box_shape: &NonUniformRoundedRect,
        offset: Vec2,
        spread: f64,
        std_dev: f64,
        color: Color,
        kind: BoxShadowKind,
    ) {
        self.inner.draw_box_shadow(transform, box_shape, offset, spread, std_dev, color, kind);
    }
}
