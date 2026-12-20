//! Terminal capability detection: one write of queries, then read the replies.

use std::time::{Duration, Instant};

use super::input::{Event, Parser, Reply};
use super::tty;

#[derive(Clone, Debug)]
pub struct Caps {
    /// Kitty graphics protocol answered OK.
    pub kitty: bool,
    /// DA1 lists sixel support.
    pub sixel: bool,
    /// iTerm2 inline images (OSC 1337) are expected to work.
    pub iterm: bool,
    /// Terminal name/version from XTVERSION (empty when unknown).
    pub name: String,
    /// Cell size in pixels, when the terminal reports it.
    pub cell: Option<(u16, u16)>,
    /// Cell size in device pixels as iTerm2 itself states it: exact, where
    /// the other sources can be off by a pixel.
    pub exact_cell: Option<(u16, u16)>,
}

/// Asks iTerm2 for its exact cell size. Other terminals ignore it.
pub const ITERM_CELL_QUERY: &[u8] = b"\x1b]1337;ReportCellSize\x1b\\";

/// Kitty graphics query (1x1 RGB image, query only), cell size, text area size,
/// iTerm2's cell size, XTVERSION, and DA1 last: every terminal answers DA1,
/// so it marks the end.
const QUERIES: &[u8] =
    b"\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\\x1b[16t\x1b[14t\x1b]1337;ReportCellSize\x1b\\\x1b[>q\x1b[c";

/// Longest we wait for the terminal to answer. Local terminals answer in a few
/// milliseconds; this only bounds a slow SSH link or a terminal that never
/// answers DA1.
const TIMEOUT: Duration = Duration::from_millis(400);

/// Detect capabilities. Must be called in raw mode. Any real key presses that
/// arrive meanwhile are returned so they are not lost.
pub fn detect() -> (Caps, Vec<Event>) {
    let mut caps =
        Caps { kitty: false, sixel: false, iterm: false, name: String::new(), cell: None, exact_cell: None };
    let mut text_px: Option<(u32, u32)> = None;
    let mut leftover = Vec::new();

    tty::write_all(QUERIES);

    let mut parser = Parser::new();
    let mut buf = [0u8; 1024];
    let mut events = Vec::new();
    let deadline = Instant::now() + TIMEOUT;
    let mut done = false;
    while !done {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        let n = match tty::read_input(&mut buf, left.as_millis() as i32) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        parser.feed(&buf[..n], &mut events);
        for ev in events.drain(..) {
            match ev {
                Event::Reply(Reply::KittyGraphics(ok)) => caps.kitty = ok,
                Event::Reply(Reply::CellSize { w, h }) if w > 0 && h > 0 => caps.cell = Some((w, h)),
                Event::Reply(Reply::TextAreaPx { w, h }) => text_px = Some((w, h)),
                Event::Reply(Reply::XtVersion(name)) => caps.name = name,
                Event::Reply(Reply::ItermCell { w, h }) => caps.exact_cell = Some((w, h)),
                Event::Reply(Reply::Da1 { sixel }) => {
                    caps.sixel = sixel;
                    done = true;
                }
                Event::Reply(_) => {}
                other => leftover.push(other),
            }
        }
    }

    // Fallbacks for the cell size: text area / grid, then the kernel's idea.
    let ws = tty::size();
    if caps.cell.is_none() {
        if let Some((w, h)) = text_px.filter(|&(w, h)| w > 0 && h > 0) {
            caps.cell = Some(((w / ws.cols as u32) as u16, (h / ws.rows as u32) as u16));
        } else if ws.xpx > 0 && ws.ypx > 0 {
            caps.cell = Some((ws.xpx / ws.cols, ws.ypx / ws.rows));
        }
    }
    caps.cell = caps.cell.filter(|&(w, h)| w >= 2 && h >= 4);

    let env = |k: &str| std::env::var(k).unwrap_or_default();
    caps.iterm = caps.name.starts_with("iTerm2")
        || env("TERM_PROGRAM") == "iTerm.app"
        || env("LC_TERMINAL") == "iTerm2"
        || caps.name.starts_with("WezTerm")
        || env("TERM_PROGRAM") == "WezTerm";

    (caps, leftover)
}
