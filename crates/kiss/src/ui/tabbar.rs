//! The tab bar of the built-in tabs (`kiss -t` without a multiplexer).

use unicode_width::UnicodeWidthChar;

use crate::paint::push_goto;

const BAR: &[u8] = b"\x1b[0m\x1b[48;2;32;34;40m\x1b[38;2;150;155;165m";
const ACTIVE: &[u8] = b"\x1b[48;2;70;110;200m\x1b[38;2;255;255;255m\x1b[1m";
const HINT: &str = "Ctrl+\\ switch tab";

/// Which tab a click on the bar at `col` selects, given the labels drawn.
pub fn hit(labels: &[String], col: u16) -> Option<usize> {
    let mut start = 0usize;
    for (index, label) in labels.iter().enumerate() {
        let end = start + cell_width(label) + 2;
        if (col as usize) >= start && (col as usize) < end {
            return Some(index);
        }
        start = end;
    }
    None
}

fn cell_width(text: &str) -> usize {
    text.chars().map(|c| c.width().unwrap_or(0)).sum()
}

/// Shorten `text` to at most `max` cells.
pub fn fit(text: &str, max: usize) -> String {
    if cell_width(text) <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > max {
            break;
        }
        out.push(c);
        used += w;
    }
    out.push('…');
    out
}

/// Draw the bar on `row`. The cursor is left wherever the bar ends: callers
/// that care save and restore it.
pub fn render(row: u16, cols: u16, labels: &[String], active: usize, out: &mut Vec<u8>) {
    push_goto(out, row, 0);
    out.extend_from_slice(BAR);
    let cols = cols as usize;
    let mut used = 0;
    for (index, label) in labels.iter().enumerate() {
        let width = cell_width(label) + 2;
        if used + width > cols {
            break;
        }
        if index == active {
            out.extend_from_slice(ACTIVE);
        }
        out.push(b' ');
        out.extend_from_slice(label.as_bytes());
        out.push(b' ');
        if index == active {
            out.extend_from_slice(BAR);
        }
        used += width;
    }
    let hint = if cols > used + HINT.len() + 2 { HINT } else { "" };
    out.extend(std::iter::repeat_n(b' ', cols - used - hint.len() - usize::from(!hint.is_empty())));
    out.extend_from_slice(hint.as_bytes());
    if !hint.is_empty() {
        out.push(b' ');
    }
    out.extend_from_slice(b"\x1b[0m");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels() -> Vec<String> {
        vec!["1 shell".to_string(), "2 Example Domain".to_string()]
    }

    #[test]
    fn bar_fills_the_row_and_marks_the_active_tab() {
        let mut out = Vec::new();
        render(9, 60, &labels(), 1, &mut out);
        let mut p = vt100::Parser::new(10.try_into().unwrap(), 60.try_into().unwrap(), 0);
        p.process(&out);
        let row = p.screen().contents_between(9, 0, 9, 60);
        assert!(row.starts_with(" 1 shell  2 Example Domain "), "{row:?}");
        assert!(row.trim_end().ends_with("Ctrl+\\ switch tab"), "{row:?}");
        assert!(!p.screen().cell(9, 2).unwrap().bold());
        assert!(p.screen().cell(9, 12).unwrap().bold(), "the active tab is highlighted");
        assert_ne!(p.screen().cell(9, 59).unwrap().bgcolor(), vt100::Color::Default, "bar reaches the edge");
    }

    #[test]
    fn clicks_map_to_tabs() {
        assert_eq!(hit(&labels(), 0), Some(0));
        assert_eq!(hit(&labels(), 8), Some(0));
        assert_eq!(hit(&labels(), 9), Some(1));
        assert_eq!(hit(&labels(), 26), Some(1));
        assert_eq!(hit(&labels(), 27), None);
    }

    #[test]
    fn long_titles_are_shortened() {
        assert_eq!(fit("short", 10), "short");
        assert_eq!(fit("a very long page title", 10), "a very lo…");
        let mut out = Vec::new();
        render(0, 12, &labels(), 0, &mut out); // too narrow for the second tab and the hint
        let mut p = vt100::Parser::new(2.try_into().unwrap(), 12.try_into().unwrap(), 0);
        p.process(&out);
        assert_eq!(p.screen().contents_between(0, 0, 0, 12).trim_end(), " 1 shell");
    }
}
