//! The opening animation: a red mouth that kisses twice and turns into the
//! word KISS. It is drawn below whatever is already in the terminal, without
//! clearing it, and needs true colour and 52 columns.
//!
//! This is a port of the Python prototype `kiss-splash`, frame for frame: the
//! test at the bottom holds a fingerprint of that script's output.

use std::collections::HashSet;
use std::f64::consts::PI;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::term::tty;

/// The grid, in "pixels": each terminal row shows two of them (half blocks).
const W: i32 = 52;
const H: i32 = 18;
/// Terminal rows the animation takes.
const ROWS: i32 = H / 2;
const FPS: u64 = 30;

/// The word it ends on.
const ART: [&str; 6] = [
    "██╗  ██╗██╗███████╗███████╗",
    "██║ ██╔╝██║██╔════╝██╔════╝",
    "█████╔╝ ██║███████╗███████╗",
    "██╔═██╗ ██║╚════██║╚════██║",
    "██║  ██╗██║███████║███████║",
    "╚═╝  ╚═╝╚═╝╚══════╝╚══════╝",
];
const ART_COLS: i32 = 27;
/// Where the word starts inside the grid: column, and terminal row.
const ART_X: i32 = (W - ART_COLS) / 2;
const ART_Y: i32 = (ROWS - ART.len() as i32) / 2;

type Pixel = (i32, i32);

/// The mouth. `pucker` 0 is at rest, 1 is a kiss: narrower and fuller.
fn lips(pucker: f64) -> Vec<Pixel> {
    let mut pixels = Vec::new();
    let sx = 1.0 - 0.38 * pucker;
    let sy = 1.0 + 0.25 * pucker;
    for y in 0..H {
        for x in 0..W {
            let u = (x as f64 - (W - 1) as f64 / 2.0) / ((W as f64 / 2.0 - 1.0) * sx);
            let v = (y as f64 - (H - 1) as f64 / 2.0) / ((H as f64 / 2.0 - 1.0) * sy);
            if u.abs() >= 1.0 {
                continue;
            }
            let body = (1.0 - u * u).powf(0.75);
            // The dip in the middle of the upper lip.
            let top = -0.85 * body + 0.32 * (-(u / 0.16).powi(2)).exp() * body;
            let bottom = 0.95 * body;
            if !(top < v && v < bottom) {
                continue;
            }
            // The line between the lips.
            let gap = 0.07 * (1.0 - u * u) + 0.02 * pucker;
            let mid = 0.05 - 0.04 * (-(u / 0.3).powi(2)).exp();
            if (v - mid).abs() < gap && u.abs() < 0.97 {
                continue;
            }
            pixels.push((x, y));
        }
    }
    pixels
}

/// Where the mouth's pixels fly to: every full block of the word is two pixels.
fn word() -> Vec<Pixel> {
    let mut pixels = Vec::new();
    for (r, row) in ART.iter().enumerate() {
        for (c, ch) in row.chars().enumerate() {
            if ch == '█' {
                let (x, y) = (ART_X + c as i32, 2 * (ART_Y + r as i32));
                pixels.extend([(x, y), (x, y + 1)]);
            }
        }
    }
    pixels
}

/// Red, lighter at the top and darker at the bottom.
fn color(y: i32, glow: f64, fade: f64) -> [i64; 3] {
    let t = y as f64 / (H - 1) as f64;
    let r = 235.0 - 70.0 * t + 20.0 * glow;
    let g = 30.0 + 40.0 * (1.0 - t) * 0.5 + 90.0 * glow;
    let b = 55.0 - 20.0 * t + 70.0 * glow;
    [r, g, b].map(|c| ((c * fade) as i64).clamp(0, 255))
}

fn fg(out: &mut String, [r, g, b]: [i64; 3]) {
    out.push_str(&format!("\x1b[38;2;{r};{g};{b}m"));
}

/// One frame of pixels as half blocks: `ROWS` lines, each `pad` columns in.
fn render(pixels: &HashSet<Pixel>, glow: f64, fade: f64, pad: usize) -> String {
    let mut out = String::new();
    for ry in (0..H).step_by(2) {
        out.push_str(&" ".repeat(pad));
        for x in 0..W {
            match (pixels.contains(&(x, ry)), pixels.contains(&(x, ry + 1))) {
                (true, true) => {
                    let [r, g, b] = color(ry + 1, glow, fade);
                    fg(&mut out, color(ry, glow, fade));
                    out.push_str(&format!("\x1b[48;2;{r};{g};{b}m▀"));
                }
                (true, false) => {
                    out.push_str("\x1b[49m");
                    fg(&mut out, color(ry, glow, fade));
                    out.push('▀');
                }
                (false, true) => {
                    out.push_str("\x1b[49m");
                    fg(&mut out, color(ry + 1, glow, fade));
                    out.push('▄');
                }
                (false, false) => out.push_str("\x1b[0m "),
            }
        }
        out.push_str("\x1b[0m\x1b[K\n");
    }
    out
}

/// The word as characters: blocks in bright red, their outline in dark red.
fn render_text(glow: f64, outline: f64, pad: usize) -> String {
    let mut out = String::new();
    for ry in 0..ROWS {
        out.push_str(&" ".repeat(pad + ART_X as usize));
        if let Some(row) = usize::try_from(ry - ART_Y).ok().and_then(|r| ART.get(r)) {
            for ch in row.chars() {
                if ch == '█' {
                    fg(&mut out, color(2 * ry, glow, 1.0));
                    out.push('█');
                } else if ch == ' ' || outline <= 0.0 {
                    out.push(' ');
                } else {
                    fg(&mut out, color(2 * ry, 0.0, 0.62 * outline));
                    out.push(ch);
                }
            }
        }
        out.push_str("\x1b[0m\x1b[K\n");
    }
    out
}

fn ease(t: f64) -> f64 {
    t * t * (3.0 - 2.0 * t)
}

/// The Mersenne Twister, seeded and read the way Python's `random.Random`
/// does it, so that the particles fly exactly as in the prototype.
struct Random {
    state: [u32; 624],
    index: usize,
}

impl Random {
    fn new(seed: u32) -> Random {
        let mut mt = [0u32; 624];
        mt[0] = 19650218;
        for i in 1..624 {
            mt[i] = 1812433253u32.wrapping_mul(mt[i - 1] ^ (mt[i - 1] >> 30)).wrapping_add(i as u32);
        }
        // Python seeds from an array holding the number.
        let mut i = 1;
        for _ in 0..624 {
            mt[i] = (mt[i] ^ (mt[i - 1] ^ (mt[i - 1] >> 30)).wrapping_mul(1664525)).wrapping_add(seed);
            i += 1;
            if i >= 624 {
                mt[0] = mt[623];
                i = 1;
            }
        }
        for _ in 0..623 {
            mt[i] = (mt[i] ^ (mt[i - 1] ^ (mt[i - 1] >> 30)).wrapping_mul(1566083941)).wrapping_sub(i as u32);
            i += 1;
            if i >= 624 {
                mt[0] = mt[623];
                i = 1;
            }
        }
        mt[0] = 0x8000_0000;
        Random { state: mt, index: 624 }
    }

    fn next_u32(&mut self) -> u32 {
        if self.index >= 624 {
            for i in 0..624 {
                let y = (self.state[i] & 0x8000_0000) | (self.state[(i + 1) % 624] & 0x7fff_ffff);
                let mut next = self.state[(i + 397) % 624] ^ (y >> 1);
                if y & 1 != 0 {
                    next ^= 0x9908_b0df;
                }
                self.state[i] = next;
            }
            self.index = 0;
        }
        let mut y = self.state[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^ (y >> 18)
    }

    /// A number in [0, 1).
    fn random(&mut self) -> f64 {
        let (a, b) = ((self.next_u32() >> 5) as f64, (self.next_u32() >> 6) as f64);
        (a * 67108864.0 + b) * (1.0 / 9007199254740992.0)
    }
}

/// Every frame, in order, to `show`; it stops when `show` says no.
fn frames(pad: usize, mut show: impl FnMut(String) -> bool) {
    // 1. The mouth appears.
    let base: HashSet<Pixel> = lips(0.0).into_iter().collect();
    for i in 0..12 {
        if !show(render(&base, 0.0, (i + 1) as f64 / 12.0, pad)) {
            return;
        }
    }
    // 2. Two kisses.
    for _ in 0..2 {
        for i in 0..24 {
            let p = (PI * i as f64 / 23.0).sin();
            if !show(render(&lips(p).into_iter().collect(), 0.25 * p, 1.0, pad)) {
                return;
            }
        }
    }
    // 3. The mouth becomes the word: each pixel flies to a place in it, after
    // a random delay, and the pixels that are not needed fade out.
    let (mut src, mut dst) = (lips(0.0), word());
    src.sort();
    dst.sort();
    let mut rnd = Random::new(7);
    let step = src.len() as f64 / dst.len() as f64;
    let pairs: Vec<(Pixel, Pixel, f64)> =
        dst.iter().enumerate().map(|(j, d)| (src[(j as f64 * step) as usize], *d, 0.35 * rnd.random())).collect();
    let leftovers: Vec<Pixel> = if step > 1.0 {
        src.iter().enumerate().filter(|(k, _)| (*k as f64 / step).trunc() * step != *k as f64).map(|(_, p)| *p).collect()
    } else {
        Vec::new()
    };
    const STEPS: i32 = 36;
    for i in 0..=STEPS {
        let t = i as f64 / STEPS as f64;
        let mut pixels = HashSet::new();
        for ((sx, sy), (dx, dy), delay) in &pairs {
            let k = ease(((t - delay) / (1.0 - 0.35)).clamp(0.0, 1.0));
            // They rise a little on the way.
            let arc = (PI * k).sin() * 3.0;
            let x = *sx as f64 + (dx - sx) as f64 * k;
            let y = *sy as f64 + (dy - sy) as f64 * k - arc;
            pixels.insert((x.round_ties_even() as i32, y.round_ties_even() as i32));
        }
        for pixel in leftovers.iter().step_by(3) {
            if rnd.random() > t * 1.4 {
                pixels.insert(*pixel);
            }
        }
        if !show(render(&pixels, 0.3 * (PI * t).sin(), 1.0, pad)) {
            return;
        }
    }
    // 4. The landed pixels become characters and their outline appears.
    for i in 0..12 {
        if !show(render_text(0.0, (i + 1) as f64 / 12.0, pad)) {
            return;
        }
    }
    // 5. The word glows.
    for i in 0..30 {
        if !show(render_text(0.5 * (1.0 - (PI * i as f64 / 15.0).sin().abs()), 1.0, pad)) {
            return;
        }
    }
    show(render_text(0.0, 1.0, pad));
}

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_interrupt(_signal: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

/// What happened when the animation was asked for.
#[derive(Debug, PartialEq, Eq)]
pub enum Played {
    Yes,
    /// Not a terminal, or one too small for it.
    No,
    /// Stopped with Ctrl+C.
    Interrupted,
}

/// Play the animation below the cursor. The cursor ends below the word.
pub fn play() -> Played {
    let size = tty::size();
    if unsafe { libc::isatty(1) } != 1 || (size.cols as i32) < W || (size.rows as i32) <= ROWS {
        return Played::No;
    }
    let pad = (size.cols as usize - W as usize) / 2;
    let up = format!("\x1b[{ROWS}A");

    // Ctrl+C must not leave the cursor hidden.
    let handler = on_interrupt as extern "C" fn(libc::c_int) as libc::sighandler_t;
    let previous = unsafe { libc::signal(libc::SIGINT, handler) };
    // Make room below the cursor (the screen scrolls if it has to), then
    // every frame is written over the one before.
    tty::write_all(format!("\x1b[?25l{}", "\n".repeat(ROWS as usize)).as_bytes());
    frames(pad, |frame| {
        tty::write_all(format!("{up}\r{frame}").as_bytes());
        std::thread::sleep(Duration::from_millis(1000 / FPS));
        !INTERRUPTED.load(Ordering::SeqCst)
    });
    tty::write_all(b"\x1b[0m\x1b[?25h");
    unsafe { libc::signal(libc::SIGINT, previous) };
    if INTERRUPTED.load(Ordering::SeqCst) { Played::Interrupted } else { Played::Yes }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fnv(hash: &mut u64, bytes: &[u8]) {
        for byte in bytes {
            *hash = (*hash ^ *byte as u64).wrapping_mul(0x100000001b3);
        }
    }

    #[test]
    fn python_random_is_reproduced() {
        // random.Random(7).random(), three times.
        let mut rnd = Random::new(7);
        let got = [rnd.random(), rnd.random(), rnd.random()];
        assert_eq!(got, PYTHON_RANDOM_7);
    }

    #[test]
    fn frames_match_the_python_prototype() {
        // The prototype in an 80-column terminal: 14 columns of padding.
        let (mut hash, mut count) = (0xcbf29ce484222325u64, 0);
        frames(14, |frame| {
            fnv(&mut hash, frame.as_bytes());
            count += 1;
            true
        });
        assert_eq!((count, hash), PYTHON_FRAMES);
    }

    #[test]
    fn it_ends_on_the_word_and_can_be_stopped() {
        let mut last = String::new();
        frames(0, |frame| {
            last = frame;
            true
        });
        assert_eq!(last.lines().count(), ROWS as usize);
        // Without the colour codes, the word is there as characters.
        let mut plain = String::new();
        let mut chars = last.chars();
        while let Some(ch) = chars.next() {
            if ch == '\x1b' {
                chars.by_ref().find(|c| c.is_ascii_alphabetic());
            } else {
                plain.push(ch);
            }
        }
        for row in ART {
            assert!(plain.contains(row), "{row} is missing");
        }

        let mut shown = 0;
        frames(0, |_| {
            shown += 1;
            shown < 5
        });
        assert_eq!(shown, 5);
    }

    const PYTHON_RANDOM_7: [f64; 3] = [0.32383276483316237, 0.15084917392450192, 0.6509344730398537];
    const PYTHON_FRAMES: (usize, u64) = (140, 0xa8a8e619c0f55244);
}
