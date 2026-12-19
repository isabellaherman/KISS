//! Text mode: the page's text is written by the terminal, not painted.
//!
//! A user stylesheet lays every page out with the KISS Cell font (see
//! `tools/make_cell_font.py`): all characters are one terminal cell wide and
//! have no outline. A script then reports which text is visible and where.
//! The list of wide characters in `text.js` must match the font's.

use base64::Engine as _;
use kiss_proto::TextRun;
use servo::JSValue;

const FONT: &[u8] = include_bytes!("../assets/kiss-cell.ttf");
const FONT_BOLD: &[u8] = include_bytes!("../assets/kiss-cell-bold.ttf");
/// The font's faces as files, for registering with the system.
pub const FACES: [(&str, &[u8]); 2] = [("KISSCell.ttf", FONT), ("KISSCell-Bold.ttf", FONT_BOLD)];
const SCRIPT: &str = include_str!("text.js");
/// Advance of every KISS Cell glyph, in ems.
const ADVANCE: f32 = 0.5;

/// The rules that put all text on the cell grid. `cell_w` and `cell_h` are CSS pixels.
/// "KISS Cell" is the local font (see `fonts.rs`); the `@font-face` copy is
/// for when that could not be registered.
/// Fields are centred on their line: Servo sits them on the baseline, a row
/// above the label they belong to.
pub fn stylesheet(cell_w: f32, cell_h: f32) -> String {
    let font = base64::engine::general_purpose::STANDARD.encode(FONT);
    format!(
        "@font-face {{ font-family: \"KISS Cell Web\"; src: url(data:font/ttf;base64,{font}) format(\"truetype\"); font-weight: 1 1000; }}\
         *, ::before, ::after, ::marker, ::placeholder {{\
         font-family: \"KISS Cell\", \"KISS Cell Web\" !important;\
         font-size: {:.4}px !important;\
         line-height: {:.4}px !important;\
         letter-spacing: 0 !important;\
         word-spacing: 0 !important;\
         font-style: normal !important;\
         font-variant-ligatures: none !important;\
         font-synthesis: none !important;\
         text-shadow: none !important;\
         }}\
         input, select, button, textarea {{ vertical-align: middle !important; }}",
        cell_w / ADVANCE,
        cell_h
    )
}

/// The script that reports the visible text for this cell size. Unless
/// `force`d, it answers "unchanged" when the page says nothing happened.
pub fn script(cell_w: f32, cell_h: f32, force: bool) -> String {
    SCRIPT
        .replace("__CW__", &format!("{cell_w:.4}"))
        .replace("__CH__", &format!("{cell_h:.4}"))
        .replace("__FORCE__", if force { "true" } else { "false" })
}

/// What the script found.
#[derive(Default)]
pub struct PageText {
    pub scroll_y: f64,
    /// False when the page did not get the cell font (its text is then painted).
    pub font_works: bool,
    /// The text is what it was at the last call; `runs` is empty.
    pub unchanged: bool,
    /// How long the script took, in milliseconds.
    pub took: f64,
    pub runs: Vec<TextRun>,
}

/// Decode the script's flat result. Anything unexpected ends the list.
pub fn parse(value: &JSValue) -> PageText {
    let JSValue::Array(items) = value else { return PageText::default() };
    let number = |v: Option<&JSValue>| match v {
        Some(JSValue::Number(n)) => Some(*n),
        Some(JSValue::Boolean(b)) => Some(*b as u8 as f64),
        _ => None,
    };
    let mut page = PageText {
        scroll_y: number(items.first()).unwrap_or(0.0),
        font_works: number(items.get(1)).unwrap_or(0.0) != 0.0,
        unchanged: number(items.get(1)).unwrap_or(0.0) < 0.0,
        took: number(items.get(2)).unwrap_or(0.0),
        runs: Vec::new(),
    };
    for run in items.get(3..).unwrap_or(&[]).chunks_exact(5) {
        let (Some(col), Some(row), Some(rgb), Some(bold), JSValue::String(text)) =
            (number(run.first()), number(run.get(1)), number(run.get(2)), number(run.get(3)), &run[4])
        else {
            break;
        };
        if !(0.0..65535.0).contains(&row) || !(-4096.0..65535.0).contains(&col) {
            continue;
        }
        // A run that starts left of the screen keeps only what is on it.
        let cut = (-col).max(0.0) as usize;
        let text: String = text.chars().skip(cut).filter(|c| !c.is_control()).collect();
        if text.is_empty() {
            continue;
        }
        let rgb = rgb as u32;
        page.runs.push(TextRun {
            col: col.max(0.0) as u16,
            row: row as u16,
            color: [(rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8],
            bold: bold != 0.0,
            text,
        });
    }
    page
}
