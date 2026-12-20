//! Top row: back / forward / reload buttons and the URL field. Bottom row: status.

use crate::paint::{push_goto, push_num};
use crate::term::input::{Key, Mods};

/// Columns used by the buttons before the URL field starts.
const BUTTONS: &str = " ❮  ❯  ↻  ";
const BUTTONS_WIDTH: u16 = 10;

const BAR_BG: &[u8] = b"\x1b[48;2;38;42;50m";
const BAR_FG: &[u8] = b"\x1b[38;2;210;214;220m";
const BAR_DIM: &[u8] = b"\x1b[38;2;120;126;136m";
const FIELD_BG: &[u8] = b"\x1b[48;2;56;61;72m";

#[derive(Debug, PartialEq, Eq)]
pub enum NavAction {
    Back,
    Forward,
    Reload,
    Go(String),
    /// Editing started or was cancelled: just redraw.
    Redraw,
}

#[derive(Default)]
pub struct NavBar {
    pub url: String,
    pub loading: bool,
    pub can_back: bool,
    pub can_forward: bool,
    editing: bool,
    buf: Vec<char>,
    cursor: usize,
    /// The whole field is selected: the next typed character replaces it.
    select_all: bool,
}

impl NavBar {
    pub fn editing(&self) -> bool {
        self.editing
    }

    pub fn start_edit(&mut self) {
        self.editing = true;
        self.buf = self.url.chars().collect();
        self.cursor = self.buf.len();
        self.select_all = !self.buf.is_empty();
    }

    pub fn cancel_edit(&mut self) {
        self.editing = false;
        self.select_all = false;
    }

    /// A click on the bar at zero-based `col`.
    pub fn click(&mut self, col: u16) -> NavAction {
        match col {
            0..=2 => NavAction::Back,
            3..=5 => NavAction::Forward,
            6..=8 => NavAction::Reload,
            _ => {
                if self.editing {
                    self.select_all = false;
                    let offset = self.scroll_offset(usize::MAX);
                    self.cursor = (offset + (col - BUTTONS_WIDTH) as usize).min(self.buf.len());
                } else {
                    self.start_edit();
                }
                NavAction::Redraw
            }
        }
    }

    fn insert(&mut self, text: &str) {
        if self.select_all {
            self.buf.clear();
            self.cursor = 0;
            self.select_all = false;
        }
        for c in text.chars().filter(|c| !c.is_control()) {
            self.buf.insert(self.cursor, c);
            self.cursor += 1;
        }
    }

    pub fn paste(&mut self, text: &str) {
        self.insert(text.trim());
    }

    /// A key press while editing.
    pub fn key(&mut self, key: Key, mods: Mods) -> NavAction {
        let was_selected = std::mem::replace(&mut self.select_all, false);
        match (key, mods.ctrl) {
            (Key::Enter, _) => {
                self.editing = false;
                let text: String = self.buf.iter().collect();
                let text = text.trim().to_string();
                return if text.is_empty() { NavAction::Redraw } else { NavAction::Go(text) };
            }
            (Key::Esc, _) => self.editing = false,
            (Key::Char('u'), true) => {
                self.buf.clear();
                self.cursor = 0;
            }
            (Key::Char('a'), true) | (Key::Home, _) => self.cursor = 0,
            (Key::Char('e'), true) | (Key::End, _) => self.cursor = self.buf.len(),
            (Key::Char('w'), true) => {
                while self.cursor > 0 && self.buf[self.cursor - 1] == ' ' {
                    self.cursor -= 1;
                    self.buf.remove(self.cursor);
                }
                while self.cursor > 0 && !matches!(self.buf[self.cursor - 1], ' ' | '/' | '.') {
                    self.cursor -= 1;
                    self.buf.remove(self.cursor);
                }
            }
            (Key::Char(c), false) if !mods.alt => {
                self.select_all = was_selected;
                self.insert(c.encode_utf8(&mut [0; 4]));
            }
            (Key::Backspace, _) => {
                if was_selected {
                    self.buf.clear();
                    self.cursor = 0;
                } else if self.cursor > 0 {
                    self.cursor -= 1;
                    self.buf.remove(self.cursor);
                }
            }
            (Key::Delete, _) => {
                if was_selected {
                    self.buf.clear();
                    self.cursor = 0;
                } else if self.cursor < self.buf.len() {
                    self.buf.remove(self.cursor);
                }
            }
            (Key::Left, _) => self.cursor = if was_selected { 0 } else { self.cursor.saturating_sub(1) },
            (Key::Right, _) => self.cursor = (self.cursor + 1).min(self.buf.len()),
            _ => {}
        }
        NavAction::Redraw
    }

    /// First visible character so the cursor stays inside a field `width` columns wide.
    fn scroll_offset(&self, width: usize) -> usize {
        if width == usize::MAX || self.cursor < width {
            0
        } else {
            self.cursor + 1 - width
        }
    }

    /// Draw the bar on the first row. Returns the cursor column while editing.
    pub fn render(&self, cols: u16, out: &mut Vec<u8>) -> Option<u16> {
        push_goto(out, 0, 0);
        out.extend_from_slice(b"\x1b[0m");
        out.extend_from_slice(BAR_BG);
        if cols <= BUTTONS_WIDTH + 4 {
            out.extend_from_slice(b"\x1b[K\x1b[0m");
            return None;
        }

        // Buttons: dim the ones that would do nothing.
        for (i, part) in [" ❮ ", " ❯ ", " ↻ "].iter().enumerate() {
            let enabled = match i {
                0 => self.can_back,
                1 => self.can_forward,
                _ => true,
            };
            out.extend_from_slice(if enabled { BAR_FG } else { BAR_DIM });
            let glyph = if i == 2 && self.loading { " ✕ " } else { part };
            out.extend_from_slice(glyph.as_bytes());
        }
        out.push(b' ');
        debug_assert_eq!(BUTTONS.chars().count() as u16, BUTTONS_WIDTH);

        let width = (cols - BUTTONS_WIDTH - 1) as usize;
        out.extend_from_slice(FIELD_BG);
        out.extend_from_slice(BAR_FG);
        let mut cursor_col = None;
        let shown: String = if self.editing {
            let offset = self.scroll_offset(width);
            cursor_col = Some(BUTTONS_WIDTH + (self.cursor - offset) as u16);
            if self.select_all {
                out.extend_from_slice(b"\x1b[7m");
            }
            self.buf.iter().skip(offset).take(width).collect()
        } else {
            self.url.chars().take(width).collect()
        };
        let used = shown.chars().count();
        out.extend_from_slice(shown.as_bytes());
        out.extend_from_slice(b"\x1b[27m");
        out.extend(std::iter::repeat_n(b' ', width - used));
        out.extend_from_slice(BAR_BG);
        out.extend_from_slice(b" \x1b[0m");
        cursor_col
    }
}

/// Columns the message on the left always keeps.
const STATUS_LEFT_MIN: usize = 12;
/// Columns kept for the numbers, long and short form, so that the line does
/// not rearrange itself when a number gains a digit.
const STATS_ROOM: [usize; 2] = [58, 36];

/// What fits on a status line `cols` wide: which form of the numbers (0 long,
/// 1 short) and which hint. Wider terminals get more; the numbers go before
/// the keys do, down to the hint that says how to quit.
fn status_layout(cols: usize, stats: [&str; 2], hints: &[&str]) -> (Option<usize>, Option<usize>) {
    let room = |form: usize| STATS_ROOM[form].max(stats[form].chars().count());
    let fits = |form: Option<usize>, hint: Option<usize>| {
        let stats = form.map_or(0, |f| 2 + room(f));
        let hint = hint.map_or(0, |h| 2 + hints[h].chars().count());
        cols >= 1 + STATUS_LEFT_MIN + stats + hint + 1
    };
    let last = hints.len().checked_sub(1);
    let have_stats = !stats[0].is_empty();
    let mut choices: Vec<(Option<usize>, Option<usize>)> = Vec::new();
    if have_stats {
        choices.extend((0..hints.len()).map(|h| (Some(0), Some(h))));
        choices.push((Some(1), last));
        choices.push((Some(1), None));
    }
    choices.extend((0..hints.len()).map(|h| (None, Some(h))));
    choices.into_iter().find(|&(form, hint)| fits(form, hint)).unwrap_or((None, None))
}

/// Draw the status line on `row`: the `left` message, then as much as fits of
/// the numbers (`stats`: long and short form) and of `hints` (longest first).
pub fn render_status(row: u16, cols: u16, left: &str, stats: [&str; 2], hints: &[&str], out: &mut Vec<u8>) {
    push_goto(out, row, 0);
    out.extend_from_slice(b"\x1b[0m");
    out.extend_from_slice(BAR_BG);
    out.extend_from_slice(BAR_FG);
    let cols = cols as usize;
    let (form, hint) = status_layout(cols, stats, hints);
    let numbers = form.map(|f| format!("{:>width$}", stats[f], width = STATS_ROOM[f])).unwrap_or_default();
    let hint = hint.map_or("", |h| hints[h]);
    let between = if numbers.is_empty() || hint.is_empty() { 0 } else { 2 };
    let right_len = numbers.chars().count() + between + hint.chars().count();

    let left_room = if right_len > 0 { cols.saturating_sub(right_len + 2) } else { cols.saturating_sub(1) };
    out.push(b' ');
    let left: String = left.chars().filter(|c| !c.is_control()).take(left_room.saturating_sub(1)).collect();
    let mut used = 1 + left.chars().count();
    out.extend_from_slice(left.as_bytes());
    if right_len > 0 && cols > used + right_len {
        let gap = cols - used - right_len - 1;
        out.extend(std::iter::repeat_n(b' ', gap));
        out.extend_from_slice(numbers.as_bytes());
        out.extend(std::iter::repeat_n(b' ', between));
        out.extend_from_slice(BAR_DIM);
        out.extend_from_slice(hint.as_bytes());
        used += gap + right_len;
    }
    out.extend(std::iter::repeat_n(b' ', cols.saturating_sub(used)));
    out.extend_from_slice(b"\x1b[0m");
}

/// Show or hide the text cursor at a zero-based position.
pub fn place_cursor(pos: Option<(u16, u16)>, out: &mut Vec<u8>) {
    match pos {
        Some((row, col)) => {
            out.extend_from_slice(b"\x1b[");
            push_num(out, row as u32 + 1);
            out.push(b';');
            push_num(out, col as u32 + 1);
            out.extend_from_slice(b"H\x1b[?25h");
        }
        None => out.extend_from_slice(b"\x1b[?25l"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(bar: &mut NavBar, text: &str) {
        for c in text.chars() {
            bar.key(Key::Char(c), Mods::NONE);
        }
    }

    #[test]
    fn typing_replaces_the_selected_url() {
        let mut bar = NavBar { url: "https://old.example".into(), ..Default::default() };
        bar.start_edit();
        typed(&mut bar, "new.example");
        assert_eq!(bar.key(Key::Enter, Mods::NONE), NavAction::Go("new.example".into()));
        assert!(!bar.editing());
    }

    #[test]
    fn arrow_keeps_the_text_and_edits_in_place() {
        let mut bar = NavBar { url: "abc".into(), ..Default::default() };
        bar.start_edit();
        bar.key(Key::Left, Mods::NONE); // deselect, cursor to start
        typed(&mut bar, "x");
        bar.key(Key::End, Mods::NONE);
        bar.key(Key::Backspace, Mods::NONE);
        assert_eq!(bar.key(Key::Enter, Mods::NONE), NavAction::Go("xab".into()));
    }

    #[test]
    fn escape_cancels() {
        let mut bar = NavBar { url: "abc".into(), ..Default::default() };
        bar.start_edit();
        typed(&mut bar, "zzz");
        assert_eq!(bar.key(Key::Esc, Mods::NONE), NavAction::Redraw);
        assert!(!bar.editing());
        assert_eq!(bar.url, "abc");
    }

    #[test]
    fn clicks_map_to_buttons() {
        let mut bar = NavBar::default();
        assert_eq!(bar.click(1), NavAction::Back);
        assert_eq!(bar.click(4), NavAction::Forward);
        assert_eq!(bar.click(7), NavAction::Reload);
        assert_eq!(bar.click(20), NavAction::Redraw);
        assert!(bar.editing());
    }

    #[test]
    fn renders_exactly_one_row_of_cells() {
        let bar = NavBar { url: "https://example.com/a/very/long/path/that/overflows".into(), ..Default::default() };
        let mut out = Vec::new();
        bar.render(30, &mut out);
        render_status(2, 30, "loading", ["", ""], &["^Q quit"], &mut out);
        let mut p = vt100::Parser::new(3.try_into().unwrap(), 30.try_into().unwrap(), 0);
        p.process(&out);
        let row0 = p.screen().contents_between(0, 0, 0, 30);
        // 30 columns: 10 for the buttons, 19 for the (truncated) address, 1 of padding.
        assert_eq!(row0, " ❮  ❯  ↻  https://example.com ");
        // Nothing spilled onto the middle row.
        assert_eq!(p.screen().contents_between(1, 0, 1, 30).trim(), "");
        let row2 = p.screen().contents_between(2, 0, 2, 30);
        assert!(row2.starts_with(" loading") && row2.trim_end().ends_with("^Q quit"), "{row2:?}");
    }

    #[test]
    fn the_status_line_shows_what_fits() {
        let long = "sent 3.4 MB (12 kB/s)  mem 38 MB  cpu 2%  frame 14 ms";
        let short = "↑3.4 MB 12 kB/s  38 MB  2%  14 ms";
        let hints = ["^L address  ^R reload  Alt+←/→ history  Alt+J JavaScript  ^Q quit", "^L address  ^Q quit", "^Q quit"];
        let line = |cols: u16| {
            let mut out = Vec::new();
            render_status(0, cols, "Example Domain", [long, short], &hints, &mut out);
            let mut p = vt100::Parser::new(2.try_into().unwrap(), cols.try_into().unwrap(), 0);
            p.process(&out);
            let row = p.screen().contents_between(0, 0, 0, cols);
            // Exactly one row, whatever the width.
            assert_eq!(p.screen().contents_between(1, 0, 1, cols).trim(), "", "{cols} columns spilled");
            assert!(row.chars().count() <= cols as usize, "{cols}: {row:?}");
            row.trim_end().to_string()
        };
        // Wide: everything.
        let wide = line(160);
        assert!(wide.starts_with(" Example Domain") && wide.contains(long) && wide.ends_with(hints[0]), "{wide:?}");
        // Less room: the keys give way first, the numbers stay.
        let medium = line(100);
        assert!(medium.contains(long) && medium.ends_with("  ^L address  ^Q quit") && !medium.contains("reload"), "{medium:?}");
        // The classic 80 columns: short numbers, and still how to quit.
        let classic = line(80);
        assert!(classic.starts_with(" Example Domain") && classic.contains(short) && classic.ends_with("  ^Q quit"), "{classic:?}");
        assert!(!classic.contains("sent"), "{classic:?}");
        // Narrow: the numbers alone, then only the way out, then only the message.
        let narrow = line(56);
        assert!(narrow.contains(short) && !narrow.contains("quit"), "{narrow:?}");
        let tiny = line(40);
        assert!(tiny.ends_with("^Q quit") && !tiny.contains('↑'), "{tiny:?}");
        assert_eq!(line(18), " Example Domain");
        // The numbers keep their place when one of them changes length.
        let mut a = Vec::new();
        let mut b = Vec::new();
        render_status(0, 100, "x", [long, short], &hints, &mut a);
        render_status(0, 100, "x", ["sent 3.4 MB (9 kB/s)  mem 38 MB  cpu 2%  frame 14 ms", short], &hints, &mut b);
        let end = |bytes: &[u8]| {
            let mut p = vt100::Parser::new(1.try_into().unwrap(), 100.try_into().unwrap(), 0);
            p.process(bytes);
            p.screen().contents_between(0, 0, 0, 100).find("frame 14 ms")
        };
        assert_eq!(end(&a), end(&b));
    }
}
