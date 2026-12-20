//! The browser itself: event loop, layout, history, and frame pacing.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use base64::Engine as _;

use crate::engine::lite::Lite;
use crate::engine::remote::{self, Remote};
use crate::engine::{Engine, EngineMsg, Handled, Pointer};
use crate::paint::blocks::BlockPainter;
use crate::paint::iterm::ItermPainter;
use crate::paint::kitty::KittyPainter;
use crate::paint::sixel::SixelPainter;
use crate::paint::{Area, Frame, Painter, TextGrid};
use crate::shell::{self, Shell};
use crate::stats::{self, Meter};
use crate::tabs;
use crate::term::caps::{self, Caps};
use crate::term::input::{Button, Event, Key, Mods, MouseKind, Parser, Reply};
use crate::term::tty::{self, Signal, WinSize};
use crate::ui::navbar::{self, NavAction, NavBar};
use crate::ui::tabbar;
use crate::url_input;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PainterChoice {
    Auto,
    Blocks,
    Kitty,
    Sixel,
    Iterm,
}

pub struct Options {
    pub url: Option<String>,
    pub painter: PainterChoice,
    pub fps: u32,
    pub zoom: f32,
    /// Built-in tabs: a shell tab next to the browser (`kiss -t` without a multiplexer).
    pub tabs: bool,
    /// Start with the full engine (Servo, with JavaScript) instead of the light one.
    pub full: bool,
}

enum Msg {
    Input(Event),
    InputClosed,
    Signal(Signal),
    Engine(EngineMsg),
    /// Keyboard input for the shell tab, exactly as the terminal sent it.
    Raw(Vec<u8>),
    /// The tab switch key was pressed in the shell tab.
    LeaveShell,
    /// The shell tab has output or has exited.
    Shell,
    /// A `kiss` run inside the shell tab asks for this URL (empty: just show the browser).
    Open(String),
}

/// Ctrl+\: switches between the shell tab and the browser tab.
const SWITCH_KEY: u8 = 0x1c;

/// Built-in tabs: a shell and the browser sharing one terminal. The last row
/// of the terminal is the tab bar.
struct Tabs {
    shell: Option<Shell>,
    shell_active: bool,
    /// Ctrl+Q closes the browser tab while the shell tab is in use; it is
    /// opened again on demand.
    browser_open: bool,
    /// While set, the input thread passes keys to the shell untouched.
    raw: Arc<AtomicBool>,
    wake: Arc<dyn Fn() + Send + Sync>,
    socket: Option<PathBuf>,
    /// The shell's screen changed since it was last drawn.
    dirty: bool,
    /// The bar as last drawn (labels, active tab, width).
    drawn: Option<(Vec<String>, usize, u16)>,
}

/// CSS pixels per terminal column at zoom 1: an 80-column terminal lays pages
/// out 640px wide, a 200-column one 1600px wide.
const CSS_PX_PER_COL: f32 = 8.0;
const LINE_PX: f64 = 48.0;
const WHEEL_LINES: f64 = 3.0;
/// The keys, longest first: the status line shows the longest that fits
/// beside the numbers.
const HINTS: [&str; 3] =
    ["^L address  ^R reload  Alt+←/→ history  Alt+J JavaScript  ^Q quit", "^L address  ^Q quit", "^Q quit"];

type EngineSend = Arc<dyn Fn(EngineMsg) + Send + Sync>;

const START_PAGE: &str = "<!doctype html><html><head><title>KISS Terminal</title><style>\
body{font:16px system-ui,sans-serif;margin:56px auto;max-width:640px;color:#222;background:#fff}\
h1{font-size:30px;margin:0 0 6px}p{color:#555;line-height:1.5}kbd{background:#eee;border-radius:4px;padding:1px 6px;font:14px monospace}\
td{padding:4px 18px 4px 0;color:#444}</style></head><body><h1>KISS Terminal</h1>\
<p>Type an address or a search and press Enter.</p><table>\
<tr><td><kbd>Ctrl</kbd> <kbd>L</kbd></td><td>edit the address</td></tr>\
<tr><td><kbd>Ctrl</kbd> <kbd>R</kbd></td><td>reload</td></tr>\
<tr><td><kbd>Alt</kbd> <kbd>&larr;</kbd> / <kbd>&rarr;</kbd></td><td>back / forward</td></tr>\
<tr><td><kbd>Alt</kbd> <kbd>+</kbd> / <kbd>-</kbd></td><td>zoom</td></tr>\
<tr><td><kbd>Tab</kbd></td><td>next link or field</td></tr>\
<tr><td><kbd>Ctrl</kbd> <kbd>Q</kbd></td><td>quit</td></tr></table></body></html>";

struct HistoryEntry {
    url: String,
    scroll: f64,
}

enum Pending {
    /// A fresh navigation: pushes a history entry.
    New,
    /// Moving to an existing history entry.
    Jump(usize),
    Reload,
}

struct App {
    opts: Options,
    caps: Caps,
    painter: Box<dyn Painter>,
    engine: Box<dyn Engine>,
    /// The full engine (JavaScript) is the one running.
    full: bool,
    engine_send: EngineSend,
    nav: NavBar,
    size: WinSize,
    area: Area,
    frame: Vec<u8>,
    /// Page text for painters that write it as characters.
    text: TextGrid,
    text_cell: Option<(u32, u32)>,
    frame_size: (u32, u32),
    scale: f32,
    history: Vec<HistoryEntry>,
    index: usize,
    pending: Pending,
    title: String,
    error: Option<String>,
    status: String,
    meter: Meter,
    /// The next redraw of the bars is only for the meter's numbers.
    meter_redraw: bool,
    dirty_page: bool,
    dirty_chrome: bool,
    quit: bool,
    out: Vec<u8>,
    tabs: Option<Tabs>,
}

/// The drawing method for this terminal: the best one it can show without
/// asking the user anything. iTerm2's inline images are never picked here:
/// iTerm2 puts up a confirmation for every one of them, so they are only
/// used on request (`--iterm`).
fn pick_painter(choice: PainterChoice, caps: &Caps) -> PainterChoice {
    let cell_known = caps.cell.is_some() || caps.exact_cell.is_some();
    match choice {
        PainterChoice::Auto if caps.kitty && cell_known => PainterChoice::Kitty,
        PainterChoice::Auto if caps.sixel && cell_known => PainterChoice::Sixel,
        PainterChoice::Auto => PainterChoice::Blocks,
        other => other,
    }
}

fn make_painter(choice: PainterChoice, cell: (u16, u16)) -> Box<dyn Painter> {
    match choice {
        PainterChoice::Kitty => Box::new(KittyPainter::new(cell)),
        PainterChoice::Sixel => Box::new(SixelPainter::new(cell)),
        PainterChoice::Iterm => Box::new(ItermPainter::new(cell)),
        _ => Box::new(BlockPainter::new()),
    }
}

/// Pixel size of one cell: what the kernel reports now (it follows font zoom),
/// then the terminal's answer at startup, then a common default.
///
/// The kernel's figure is the window's pixels divided by its cells, margins
/// included, so it can be a pixel too large. That does not matter to painters
/// that give images a size in cells, but a sixel image a pixel too tall spills
/// into the next row. Where iTerm2 states its exact cell size, that is used,
/// unless the two disagree by more than a pixel (the font was zoomed since).
fn cell_size(size: WinSize, caps: &Caps) -> (u16, u16) {
    let kernel = (size.xpx > 0 && size.ypx > 0 && size.cols > 0 && size.rows > 0)
        .then(|| (size.xpx / size.cols, size.ypx / size.rows))
        .filter(|cell| cell.0 >= 2 && cell.1 >= 4);
    if let Some(exact) = caps.exact_cell {
        let agrees = |k: (u16, u16)| k.0.abs_diff(exact.0) <= 1 && k.1.abs_diff(exact.1) <= 1;
        if kernel.is_none_or(agrees) {
            return exact;
        }
    }
    kernel.or(caps.cell).unwrap_or((8, 16))
}

impl App {
    fn layout(&mut self) {
        self.size = tty::size();
        let choice = pick_painter(self.opts.painter, &self.caps);
        self.painter = make_painter(choice, cell_size(self.size, &self.caps));
        // Row 0 is the nav bar, the last row is the status line; with tabs,
        // the tab bar takes one more row below it.
        let chrome_rows = if self.tabs.is_some() { 3 } else { 2 };
        self.area = Area { col: 0, row: 1, cols: self.size.cols, rows: self.size.rows.saturating_sub(chrome_rows) };
        if let Some(tabs) = self.tabs.as_mut() {
            if let Some(shell) = tabs.shell.as_mut() {
                shell.resize(self.size.rows.saturating_sub(1), self.size.cols);
            }
            tabs.dirty = true;
            tabs.drawn = None;
        }
        let (w, h) = if self.area.rows == 0 || self.area.cols == 0 { (0, 0) } else { self.painter.frame_size(self.area) };
        self.frame_size = (w, h);
        self.frame.clear();
        self.frame.resize((w * h * 4) as usize, 255);
        self.scale = if self.area.cols == 0 {
            1.0
        } else {
            (w as f32 / self.area.cols as f32) / CSS_PX_PER_COL * self.opts.zoom
        };
        self.text_cell = self.painter.text_cell();
        self.engine.resize(w, h, self.scale, self.text_cell);
        self.dirty_page = true;
        self.dirty_chrome = true;
    }

    fn status_row(&self) -> u16 {
        self.size.rows.saturating_sub(if self.tabs.is_some() { 2 } else { 1 })
    }

    fn shell_active(&self) -> bool {
        self.tabs.as_ref().is_some_and(|t| t.shell_active)
    }

    /// Whether there is something to draw.
    fn wants_frame(&self) -> bool {
        match &self.tabs {
            Some(tabs) if tabs.shell_active => tabs.dirty || tabs.drawn.is_none(),
            _ => self.dirty_page || self.dirty_chrome,
        }
    }

    /// Tab bar labels and the index of the active one.
    fn tab_labels(&self) -> Option<(Vec<String>, usize)> {
        let tabs = self.tabs.as_ref()?;
        let page = if !tabs.browser_open {
            "browser"
        } else if self.title.is_empty() {
            "new tab"
        } else {
            &self.title
        };
        let labels = vec!["1 shell".to_string(), format!("2 {}", tabbar::fit(page, 32))];
        Some((labels, if tabs.shell_active { 0 } else { 1 }))
    }

    fn open_start_page(&mut self) {
        let encoded = base64::engine::general_purpose::STANDARD.encode(START_PAGE);
        self.go(&format!("data:text/html;base64,{encoded}"));
        self.nav.url.clear();
        self.nav.start_edit();
    }

    /// Switch to the shell tab, starting the shell if there is none.
    fn show_shell(&mut self) {
        let (rows, cols) = (self.size.rows.saturating_sub(1), self.size.cols);
        let kitty = pick_painter(self.opts.painter, &self.caps) == PainterChoice::Kitty;
        let Some(tabs) = self.tabs.as_mut() else { return };
        if tabs.shell.as_ref().is_none_or(|shell| !shell.alive()) {
            let env: Vec<(String, String)> = tabs
                .socket
                .iter()
                .map(|path| (tabs::SOCKET_ENV.to_string(), path.to_string_lossy().into_owned()))
                .collect();
            match Shell::spawn(rows, cols, &env, tabs.wake.clone()) {
                Ok(shell) => tabs.shell = Some(shell),
                Err(error) => {
                    self.error = Some(format!("cannot start a shell: {error}"));
                    self.dirty_chrome = true;
                    return;
                }
            }
        }
        tabs.shell_active = true;
        tabs.raw.store(true, Ordering::SeqCst);
        tabs.dirty = true;
        tabs.drawn = None;
        if let Some(shell) = tabs.shell.as_mut() {
            shell.forget();
        }
        // Hand the screen over: our images, mouse reporting and paste mode go.
        let mut out = Vec::new();
        if kitty {
            out.extend_from_slice(tty::KITTY_DELETE_ALL);
        }
        out.extend_from_slice(b"\x1b[?1003l\x1b[?1006l\x1b[?2004l\x1b[0m\x1b[2J");
        tty::write_all(&out);
    }

    /// Switch to the browser tab. With a URL, go there; otherwise show what
    /// was there (or the start page if the tab had been closed).
    fn show_browser(&mut self, url: Option<&str>) {
        let Some(tabs) = self.tabs.as_mut() else { return };
        let was_shell = std::mem::replace(&mut tabs.shell_active, false);
        let reopened = !std::mem::replace(&mut tabs.browser_open, true);
        tabs.raw.store(false, Ordering::SeqCst);
        tabs.drawn = None;
        if was_shell {
            // Take the screen back: undo the shell's input modes, set ours.
            let mut out = shell::RESET_INPUT_MODES.to_vec();
            out.extend_from_slice(b"\x1b[?25l\x1b[?1003h\x1b[?1006h\x1b[?2004h\x1b[0m\x1b[2J");
            tty::write_all(&out);
            self.layout();
        }
        match url.filter(|u| !u.is_empty()) {
            Some(url) => {
                self.nav.cancel_edit();
                self.go(url);
            }
            None if reopened => self.open_start_page(),
            None => {}
        }
        self.dirty_chrome = true;
    }

    /// Ctrl+Q. With a shell tab still running, only the browser tab closes:
    /// quitting kiss would take the shell and whatever runs in it down too.
    fn close_tab_or_quit(&mut self) {
        let shell_alive = self.tabs.as_ref().is_some_and(|t| t.shell.as_ref().is_some_and(|s| s.alive()));
        if !shell_alive {
            return self.quit = true;
        }
        self.history.clear();
        self.index = 0;
        self.title.clear();
        self.error = None;
        self.open_start_page(); // lets go of the page that was showing
        if let Some(tabs) = self.tabs.as_mut() {
            tabs.browser_open = false;
        }
        self.show_shell();
    }

    /// The shell tab has output for us, or has exited.
    fn on_shell(&mut self) {
        let Some(tabs) = self.tabs.as_mut() else { return };
        let Some(shell) = tabs.shell.as_mut() else { return };
        if shell.pump() {
            tabs.dirty = true;
        }
        if shell.alive() {
            return;
        }
        tabs.shell = None;
        tabs.drawn = None;
        if tabs.shell_active {
            // The tab is gone: fall back to the browser, or leave with it.
            if tabs.browser_open {
                self.show_browser(None);
            } else {
                self.quit = true;
            }
        }
    }

    fn present_shell(&mut self) {
        let (rows, cols) = (self.size.rows, self.size.cols);
        let Some((labels, active)) = self.tab_labels() else { return };
        let Some(tabs) = self.tabs.as_mut() else { return };
        if rows < 3 || cols < 10 {
            return;
        }
        self.out.clear();
        self.out.extend_from_slice(b"\x1b[?2026h");
        let base = self.out.len();
        if tabs.dirty {
            if let Some(shell) = tabs.shell.as_mut() {
                shell.render(&mut self.out);
            }
        }
        // The shell's update may have run over the bar's row (a clear screen
        // does), so the bar follows every update. The cursor and colours are
        // put back where the shell left them.
        let bar = (labels, active, cols);
        if self.out.len() > base || tabs.drawn.as_ref() != Some(&bar) {
            self.out.extend_from_slice(b"\x1b7");
            tabbar::render(rows - 1, cols, &bar.0, bar.1, &mut self.out);
            self.out.extend_from_slice(b"\x1b8");
            tabs.drawn = Some(bar);
        }
        tabs.dirty = false;
        if self.out.len() > base {
            self.out.extend_from_slice(b"\x1b[?2026l");
            tty::write_all(&self.out);
        }
    }

    /// Frame pixel position of the centre of a cell in the page area.
    fn cell_to_px(&self, col: u16, row: u16) -> (f32, f32) {
        let cw = self.frame_size.0 as f32 / self.area.cols.max(1) as f32;
        let ch = self.frame_size.1 as f32 / self.area.rows.max(1) as f32;
        ((col as f32 + 0.5) * cw, (row.saturating_sub(self.area.row) as f32 + 0.5) * ch)
    }

    fn save_scroll(&mut self) {
        let scroll = self.engine.scroll_y();
        if let Some(entry) = self.history.get_mut(self.index) {
            entry.scroll = scroll;
        }
    }

    fn go(&mut self, input: &str) {
        match url_input::resolve(input) {
            Ok(url) => {
                self.save_scroll();
                self.pending = Pending::New;
                self.error = None;
                self.nav.url = url.to_string();
                self.engine.navigate(url);
            }
            Err(e) => self.error = Some(e),
        }
        self.dirty_chrome = true;
    }

    fn jump(&mut self, target: usize) {
        let Some(target_url) = self.history.get(target).map(|e| e.url.clone()) else { return };
        let Ok(url) = url::Url::parse(&target_url) else { return };
        self.save_scroll();
        self.pending = Pending::Jump(target);
        self.error = None;
        self.nav.url = display_url(&target_url);
        self.engine.navigate(url);
        self.dirty_chrome = true;
    }

    fn back(&mut self) {
        if self.index > 0 {
            self.jump(self.index - 1);
        }
    }

    fn forward(&mut self) {
        if self.index + 1 < self.history.len() {
            self.jump(self.index + 1);
        }
    }

    fn reload(&mut self) {
        if let Some(Ok(url)) = self.history.get(self.index).map(|e| url::Url::parse(&e.url)) {
            self.save_scroll();
            self.pending = Pending::Reload;
            self.error = None;
            self.engine.navigate(url);
            self.dirty_chrome = true;
        }
    }

    /// Swap the light engine for the full one, or back, and load the page again.
    fn switch_engine(&mut self) {
        let want_full = !self.full;
        match make_engine(want_full, self.engine_send.clone()) {
            Ok(engine) => {
                let current = self.history.get(self.index).map(|e| e.url.clone());
                self.engine = engine;
                self.full = want_full;
                self.layout();
                match current {
                    Some(url) => {
                        self.pending = Pending::Reload;
                        if let Ok(url) = url::Url::parse(&url) {
                            self.engine.navigate(url);
                        }
                    }
                    None => self.open_start_page(),
                }
                self.error = None;
            }
            Err(error) => self.error = Some(error),
        }
        self.dirty_chrome = true;
        self.dirty_page = true;
    }

    fn zoom(&mut self, factor: f32) {
        self.opts.zoom = if factor == 0.0 { 1.0 } else { (self.opts.zoom * factor).clamp(0.25, 5.0) };
        self.layout();
    }

    fn on_engine(&mut self, msg: EngineMsg) {
        match self.engine.handle(msg) {
            Handled::None => {}
            Handled::PageShown(url) => {
                match std::mem::replace(&mut self.pending, Pending::New) {
                    Pending::New => {
                        self.history.truncate(if self.history.is_empty() { 0 } else { self.index + 1 });
                        self.history.push(HistoryEntry { url: url.clone(), scroll: 0.0 });
                        self.index = self.history.len() - 1;
                    }
                    Pending::Jump(target) => {
                        self.index = target.min(self.history.len().saturating_sub(1));
                        let scroll = self.history[self.index].scroll;
                        self.engine.scroll_to(scroll);
                    }
                    Pending::Reload => {
                        let scroll = self.history.get(self.index).map(|e| e.scroll).unwrap_or(0.0);
                        self.engine.scroll_to(scroll);
                    }
                }
                self.nav.url = display_url(&url);
                self.title = self.engine.title().unwrap_or_default();
                self.error = None;
                self.dirty_chrome = true;
            }
            Handled::PageFailed(error) => {
                self.pending = Pending::New;
                self.error = Some(error);
                self.dirty_chrome = true;
            }
            Handled::WantsNavigate(options) => {
                // A link to an anchor in the page we are already showing: just scroll.
                let same_page = url::Url::parse(self.engine.url()).ok().is_some_and(|current| {
                    let (mut a, mut b) = (current, options.url.clone());
                    a.set_fragment(None);
                    b.set_fragment(None);
                    a == b
                });
                let is_get = options.method == http::Method::GET;
                if same_page && is_get && options.url.fragment().is_some() {
                    self.engine.scroll_to_fragment(options.url.fragment().unwrap_or(""));
                } else {
                    self.save_scroll();
                    self.pending = Pending::New;
                    self.error = None;
                    self.nav.url = options.url.to_string();
                    self.engine.follow(options);
                    self.dirty_chrome = true;
                }
            }
        }
        // The full engine learns the title after the page is already showing.
        if self.full {
            let title = self.engine.title().unwrap_or_default();
            if title != self.title {
                self.title = title;
                self.dirty_chrome = true;
            }
        }
        self.dirty_page = true;
    }

    fn on_nav_action(&mut self, action: NavAction) {
        match action {
            NavAction::Back => self.back(),
            NavAction::Forward => self.forward(),
            NavAction::Reload => self.reload(),
            NavAction::Go(text) => self.go(&text),
            NavAction::Redraw => {}
        }
        self.dirty_chrome = true;
    }

    fn on_key(&mut self, key: Key, mods: Mods) {
        // Browser shortcuts win over the page.
        match (key, mods.ctrl, mods.alt) {
            (Key::Char('q' | 'c'), true, _) => return self.close_tab_or_quit(),
            (Key::Char('\\'), true, _) if self.tabs.is_some() => return self.show_shell(),
            (Key::Char('l'), true, _) | (Key::F(6), _, _) => {
                self.nav.start_edit();
                return self.dirty_chrome = true;
            }
            (Key::Char('r'), true, _) | (Key::F(5), _, _) => return self.reload(),
            (Key::Left, _, true) | (Key::Char('b'), false, true) => return self.back(),
            (Key::Right, _, true) | (Key::Char('f'), false, true) => return self.forward(),
            (Key::Char('=' | '+'), false, true) => return self.zoom(1.1),
            (Key::Char('-'), false, true) => return self.zoom(1.0 / 1.1),
            (Key::Char('0'), false, true) => return self.zoom(0.0),
            (Key::Char('j'), false, true) => return self.switch_engine(),
            _ => {}
        }

        if self.nav.editing() {
            let action = self.nav.key(key, mods);
            return self.on_nav_action(action);
        }

        let page = self.engine.page_height();
        if !self.engine.text_input_focused() {
            match key {
                Key::Up => return self.scroll(-LINE_PX),
                Key::Down => return self.scroll(LINE_PX),
                Key::PageUp => return self.scroll(-(page - LINE_PX)),
                Key::PageDown => return self.scroll(page - LINE_PX),
                Key::Char(' ') if !mods.ctrl => return self.scroll(if mods.shift { -(page - LINE_PX) } else { page - LINE_PX }),
                Key::Home => return self.scroll(-1e9),
                Key::End => return self.scroll(1e9),
                Key::Tab => {
                    self.engine.focus_next(false);
                    return self.dirty_page = true;
                }
                Key::BackTab => {
                    self.engine.focus_next(true);
                    return self.dirty_page = true;
                }
                _ => {}
            }
        }
        self.engine.key(key, mods);
        self.dirty_page = true;
    }

    fn scroll(&mut self, dy: f64) {
        self.engine.scroll_by(0.0, dy);
        self.dirty_page = true;
    }

    fn on_mouse(&mut self, kind: MouseKind, col: u16, row: u16, mods: Mods) {
        let in_page = row >= self.area.row && row < self.area.row + self.area.rows;
        if self.tabs.is_some() && row + 1 == self.size.rows {
            if kind == MouseKind::Down(Button::Left) {
                let labels = self.tab_labels().map(|(labels, _)| labels).unwrap_or_default();
                if tabbar::hit(&labels, col) == Some(0) {
                    self.show_shell();
                }
            }
            return;
        }
        if row == 0 {
            if kind == MouseKind::Down(Button::Left) {
                let action = self.nav.click(col);
                self.on_nav_action(action);
            }
            return;
        }
        if !in_page {
            return;
        }
        let (x, y) = self.cell_to_px(col, row);
        match kind {
            MouseKind::Move | MouseKind::Drag(_) => {
                self.engine.pointer(Pointer::Move, x, y, mods);
            }
            MouseKind::Down(button) => {
                if self.nav.editing() {
                    self.nav.cancel_edit();
                    self.dirty_chrome = true;
                }
                self.engine.pointer(Pointer::Move, x, y, mods);
                self.engine.pointer(Pointer::Down(button), x, y, mods);
            }
            MouseKind::Up(button) => self.engine.pointer(Pointer::Up(button), x, y, mods),
            MouseKind::ScrollUp => self.engine.wheel(0.0, WHEEL_LINES, x, y),
            MouseKind::ScrollDown => self.engine.wheel(0.0, -WHEEL_LINES, x, y),
            MouseKind::ScrollLeft => self.engine.wheel(WHEEL_LINES, 0.0, x, y),
            MouseKind::ScrollRight => self.engine.wheel(-WHEEL_LINES, 0.0, x, y),
        }
        self.dirty_page = true;
    }

    fn on_input(&mut self, event: Event) {
        match event {
            Event::Key(key, mods) => self.on_key(key, mods),
            Event::Mouse { kind, col, row, mods } => self.on_mouse(kind, col, row, mods),
            Event::Paste(text) => {
                if self.nav.editing() {
                    self.nav.paste(&text);
                    self.dirty_chrome = true;
                } else {
                    self.engine.paste(text);
                    self.dirty_page = true;
                }
            }
            // iTerm2 answering the question asked after a resize (see `run`).
            Event::Reply(Reply::ItermCell { w, h }) => {
                let before = cell_size(self.size, &self.caps);
                self.caps.exact_cell = Some((w, h));
                if cell_size(self.size, &self.caps) != before {
                    self.layout();
                    tty::write_all(b"\x1b[0m\x1b[2J");
                }
            }
            Event::Reply(_) => {}
        }
    }

    fn status_text(&self) -> String {
        if let Some(error) = &self.error {
            return format!("⚠ {error}");
        }
        if let Some(link) = self.engine.hovered_link() {
            return link;
        }
        if self.engine.loading() {
            return "Loading…".into();
        }
        if self.full && !self.title.is_empty() {
            return format!("{} · JS", self.title);
        }
        self.title.clone()
    }

    fn present(&mut self) {
        if self.shell_active() {
            return self.present_shell();
        }
        if self.size.rows < 4 || self.size.cols < 10 {
            return;
        }
        let started = Instant::now();
        self.out.clear();
        self.out.extend_from_slice(b"\x1b[?2026h");
        let base = self.out.len();

        if self.dirty_page && self.frame_size.0 > 0 && self.frame_size.1 > 0 {
            self.engine.tick();
            let text_on = self.text_cell.is_some();
            self.engine.paint(&mut self.frame, text_on.then_some(&mut self.text));
            let frame = Frame {
                rgba: &self.frame,
                w: self.frame_size.0 as usize,
                h: self.frame_size.1 as usize,
                text: text_on.then_some(&self.text),
            };
            self.painter.paint(&frame, self.area, &mut self.out);
        }
        let page_wrote = self.out.len() > base;

        let status = self.status_text();
        let loading = self.engine.loading();
        if status != self.status || loading != self.nav.loading {
            self.status = status;
            self.dirty_chrome = true;
        }
        let bar = self.tab_labels().map(|(labels, active)| (labels, active, self.size.cols));
        let bar_changed = bar.is_some() && self.tabs.as_ref().and_then(|t| t.drawn.as_ref()) != bar.as_ref();
        if self.dirty_chrome || bar_changed || (page_wrote && self.nav.editing()) {
            self.nav.loading = loading;
            self.nav.can_back = self.index > 0;
            self.nav.can_forward = self.index + 1 < self.history.len();
            let cursor = self.nav.render(self.size.cols, &mut self.out);
            navbar::render_status(
                self.status_row(),
                self.size.cols,
                &self.status,
                self.meter.text(),
                &HINTS,
                &mut self.out,
            );
            if let (Some(bar), Some(tabs)) = (bar, self.tabs.as_mut()) {
                tabbar::render(self.size.rows - 1, self.size.cols, &bar.0, bar.1, &mut self.out);
                tabs.drawn = Some(bar);
            }
            navbar::place_cursor(cursor.map(|col| (0, col)), &mut self.out);
        }

        self.dirty_page = false;
        self.dirty_chrome = false;
        if self.out.len() > base {
            self.out.extend_from_slice(b"\x1b[?2026l");
            tty::write_all(&self.out);
        }
        if page_wrote {
            // From the engine's work to the last byte handed to the terminal.
            let now = Instant::now();
            self.meter.frame(now - started);
            self.touch_meter(now);
        } else if self.meter_redraw && self.out.len() > base {
            self.meter.own_redraw(self.out.len());
        }
        self.meter_redraw = false;
    }

    /// Something happened that the numbers in the status line should follow.
    fn touch_meter(&mut self, now: Instant) {
        let helper = self.engine.helper_pid();
        self.meter.touch(now, stats::sent(), || stats::usage_now(helper));
    }

    /// Refresh the numbers when it is time. They are redrawn only if they changed.
    fn sample_meter(&mut self, now: Instant) {
        if self.meter.due().is_some_and(|due| now >= due)
            && self.meter.sample(now, stats::sent(), stats::usage_now(self.engine.helper_pid()))
        {
            self.meter_redraw = !self.dirty_chrome;
            self.dirty_chrome = true;
        }
    }
}

/// What the address field shows for a URL (internal pages show nothing).
fn display_url(url: &str) -> String {
    if url.starts_with("data:") { String::new() } else { url.to_string() }
}

fn spawn_input_thread(tx: mpsc::Sender<Msg>, raw: Arc<AtomicBool>) {
    std::thread::Builder::new()
        .name("kiss-input".into())
        .spawn(move || {
            let mut parser = Parser::new();
            let mut buf = [0u8; 4096];
            let mut events = Vec::new();
            loop {
                // A lone ESC may be the Escape key or the start of a sequence:
                // wait briefly for the rest before deciding.
                let timeout = if parser.pending() { 30 } else { -1 };
                match tty::read_input(&mut buf, timeout) {
                    Ok(0) => parser.flush(&mut events),
                    Ok(n) => {
                        let mut bytes = &buf[..n];
                        if raw.load(Ordering::SeqCst) {
                            // Shell tab: everything goes to the shell exactly
                            // as typed, except the key that switches tabs.
                            let switch = bytes.iter().position(|b| *b == SWITCH_KEY);
                            let (for_shell, rest) = bytes.split_at(switch.unwrap_or(bytes.len()));
                            if !for_shell.is_empty() && tx.send(Msg::Raw(for_shell.to_vec())).is_err() {
                                return;
                            }
                            bytes = &[];
                            if switch.is_some() {
                                raw.store(false, Ordering::SeqCst);
                                if tx.send(Msg::LeaveShell).is_err() {
                                    return;
                                }
                                bytes = &rest[1..];
                            }
                        }
                        if !bytes.is_empty() {
                            parser.feed(bytes, &mut events);
                        }
                    }
                    Err(_) => {
                        let _ = tx.send(Msg::InputClosed);
                        return;
                    }
                }
                for event in events.drain(..) {
                    if tx.send(Msg::Input(event)).is_err() {
                        return;
                    }
                }
            }
        })
        .expect("failed to start input thread");
}

pub fn run(opts: Options) -> Result<(), String> {
    if !tty::is_tty() {
        return Err("kiss needs an interactive terminal (stdin and stdout must be a tty)".into());
    }
    tty::enter_raw().map_err(|e| format!("cannot set up the terminal: {e}"))?;
    let (caps, early_input) = caps::detect();
    let choice = pick_painter(opts.painter, &caps);
    tty::enter_screen(choice == PainterChoice::Kitty);

    let (tx, rx) = mpsc::channel::<Msg>();
    let raw = Arc::new(AtomicBool::new(false));
    spawn_input_thread(tx.clone(), raw.clone());
    let tabs = opts.tabs.then(|| {
        let (wake_tx, open_tx) = (tx.clone(), tx.clone());
        Tabs {
            shell: None,
            shell_active: false,
            browser_open: true,
            raw,
            wake: Arc::new(move || {
                let _ = wake_tx.send(Msg::Shell);
            }),
            socket: tabs::listen(move |url| {
                let _ = open_tx.send(Msg::Open(url));
            }),
            dirty: false,
            drawn: None,
        }
    });
    let signal_tx = tx.clone();
    tty::signals(move |signal| {
        let _ = signal_tx.send(Msg::Signal(signal));
    });
    let engine_tx = tx.clone();
    let send: EngineSend = Arc::new(move |msg| {
        let _ = engine_tx.send(Msg::Engine(msg));
    });
    // Without the helper, `--full` falls back to the light engine and says so.
    let (engine, full, engine_error) = match make_engine(opts.full, send.clone()) {
        Ok(engine) => (engine, opts.full, None),
        Err(error) => (make_engine(false, send.clone())?, false, Some(error)),
    };

    let frame_interval = Duration::from_millis(1000 / opts.fps.clamp(1, 120) as u64);
    let start = opts.url.clone();
    let mut app = App {
        opts,
        caps,
        painter: Box::new(BlockPainter::new()),
        engine,
        full,
        engine_send: send,
        nav: NavBar::default(),
        size: tty::size(),
        area: Area { col: 0, row: 1, cols: 0, rows: 0 },
        frame: Vec::new(),
        text: TextGrid::default(),
        text_cell: None,
        frame_size: (0, 0),
        scale: 1.0,
        history: Vec::new(),
        index: 0,
        pending: Pending::New,
        title: String::new(),
        error: None,
        status: String::new(),
        meter: Meter::new(Instant::now(), stats::sent(), stats::usage_now(None)),
        meter_redraw: false,
        dirty_page: true,
        dirty_chrome: true,
        quit: false,
        out: Vec::with_capacity(1 << 16),
        tabs,
    };
    app.layout();

    match start {
        Some(url) => app.go(&url),
        None => app.open_start_page(),
    }
    for event in early_input {
        app.on_input(event);
    }
    if let Some(error) = &engine_error {
        app.error = Some(error.clone());
    }

    let mut next_frame = Instant::now();
    while !app.quit {
        let first = if app.wants_frame() {
            match rx.recv_timeout(next_frame.saturating_duration_since(Instant::now())) {
                Ok(msg) => Some(msg),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else if let Some(due) = app.meter.due() {
            // Nothing to draw, but the numbers in the status line are still settling.
            match rx.recv_timeout(due.saturating_duration_since(Instant::now())) {
                Ok(msg) => Some(msg),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            // Nothing to draw: sleep until something happens (0% CPU when idle).
            match rx.recv() {
                Ok(msg) => Some(msg),
                Err(_) => break,
            }
        };
        if first.is_some() {
            app.touch_meter(Instant::now());
        }

        // Handle everything that is queued, keeping only the latest pointer move.
        let mut last_move: Option<Event> = None;
        let mut next = first;
        while let Some(msg) = next {
            match msg {
                Msg::Input(event @ Event::Mouse { kind: MouseKind::Move | MouseKind::Drag(_), .. }) => {
                    last_move = Some(event);
                }
                Msg::Input(event) => {
                    if let Some(pending_move) = last_move.take() {
                        app.on_input(pending_move);
                    }
                    app.on_input(event);
                }
                Msg::InputClosed => app.quit = true,
                Msg::Signal(Signal::Terminate) => app.quit = true,
                Msg::Signal(Signal::Resize) => {
                    app.layout();
                    tty::write_all(b"\x1b[0m\x1b[2J");
                    if app.caps.exact_cell.is_some() {
                        // The font may have been zoomed: ask for the cell size again.
                        tty::write_all(caps::ITERM_CELL_QUERY);
                    }
                }
                Msg::Engine(msg) => app.on_engine(msg),
                Msg::Raw(bytes) => {
                    if let Some(shell) = app.tabs.as_mut().filter(|t| t.shell_active).and_then(|t| t.shell.as_mut()) {
                        shell.write(&bytes);
                    }
                }
                Msg::LeaveShell => app.show_browser(None),
                Msg::Shell => app.on_shell(),
                Msg::Open(url) => app.show_browser(Some(&url)),
            }
            next = rx.try_recv().ok();
        }
        if let Some(pending_move) = last_move {
            app.on_input(pending_move);
        }

        app.sample_meter(Instant::now());
        if app.wants_frame() && Instant::now() >= next_frame {
            app.present();
            next_frame = Instant::now() + frame_interval;
            if app.engine.is_animating() {
                app.dirty_page = true;
            }
        }
    }

    if let Some(tabs) = app.tabs.take() {
        // Whatever a program in the shell tab switched on must not outlive us.
        tty::write_all(shell::RESET_INPUT_MODES);
        if let Some(path) = &tabs.socket {
            let _ = std::fs::remove_file(path);
        }
    }
    tty::restore();
    if let Some(error) = engine_error {
        eprintln!("kiss: {error}");
    }
    Ok(())
}

/// The light engine, or the full one in its helper process.
fn make_engine(full: bool, send: EngineSend) -> Result<Box<dyn Engine>, String> {
    if !full {
        return Ok(Box::new(Lite::new(send, 1, 1, 1.0)));
    }
    let helper = remote::find_helper().ok_or_else(|| {
        format!(
            "the full engine is not installed ({} not found next to kiss or on PATH); using the light engine. \
             Install it with: curl -fsSL https://isabellaherman.github.io/KISS/install.sh | sh -s -- --full",
            remote::HELPER
        )
    })?;
    match Remote::spawn(&helper, send) {
        Ok(engine) => Ok(Box::new(engine)),
        Err(e) => Err(format!("cannot start {}: {e}; using the light engine", helper.display())),
    }
}

/// Headless self-test and benchmark: load a page without a terminal, render it
/// at `width` x `height`, and report timings. Used by CI to prove a binary
/// works on a given distro, and to track startup cost.
/// Load a page without a terminal and report timings. With `dump`, lay the
/// page out for a `dump.0` x `dump.1` cell terminal in block mode and print
/// the text the terminal would show.
pub fn selftest(
    input: &str,
    mut width: u32,
    mut height: u32,
    png: Option<&str>,
    dump: Option<(u32, u32)>,
    full: bool,
) -> Result<(), String> {
    let t0 = Instant::now();
    let url = url_input::resolve(input)?;
    let (tx, rx) = mpsc::channel::<EngineMsg>();
    let send: Arc<dyn Fn(EngineMsg) + Send + Sync> = Arc::new(move |msg| {
        let _ = tx.send(msg);
    });
    let mut engine = make_engine(full, send)?;
    engine.resize(width, height, 1.0, None);
    let mut text = TextGrid::default();
    if let Some((cols, rows)) = dump {
        let cell = BlockPainter::new().text_cell().unwrap_or((2, 4));
        (width, height) = (cols * cell.0, rows * cell.1);
        engine.resize(width, height, cell.0 as f32 / CSS_PX_PER_COL, Some(cell));
    }
    let t_engine = t0.elapsed();
    engine.navigate(url);

    let mut frame = vec![0u8; (width * height * 4) as usize];
    let mut first_frame = None;
    let mut failure = None;
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut paint_time = Duration::ZERO;
    loop {
        // After the first frame, stop once the network has been quiet for a
        // moment. The full engine says the page has loaded before its picture
        // is ready (the first one can take a second with software OpenGL),
        // so there the wait is for the picture, and longer.
        let quiet = Duration::from_millis(if full { 1000 } else { 400 });
        let drawn = !full || dump.is_some() || frame.chunks_exact(4).any(|p| p[3] != 0);
        let wait = if first_frame.is_some() && drawn {
            quiet
        } else {
            deadline.saturating_duration_since(Instant::now()).max(quiet)
        };
        let msg = match rx.recv_timeout(wait) {
            Ok(msg) => msg,
            Err(_) => break,
        };
        match engine.handle(msg) {
            Handled::PageFailed(error) => failure = Some(error),
            Handled::WantsNavigate(options) => engine.follow(options),
            _ => {}
        }
        if engine.loading() {
            continue;
        }
        engine.tick();
        let p0 = Instant::now();
        engine.paint(&mut frame, dump.is_some().then_some(&mut text));
        paint_time = p0.elapsed();
        first_frame.get_or_insert(t0.elapsed());
        if Instant::now() > deadline {
            break;
        }
    }
    let total = t0.elapsed();

    let ink = frame.chunks_exact(4).filter(|p| p[3] > 0 && (p[0] < 235 || p[1] < 235 || p[2] < 235)).count();
    let ink_pct = ink as f64 * 100.0 / (width * height) as f64;
    if let Some(path) = png {
        let mut rgb = Vec::with_capacity((width * height * 3) as usize);
        for px in frame.chunks_exact(4) {
            rgb.extend_from_slice(&crate::paint::over_white(px));
        }
        let file = std::io::BufWriter::new(std::fs::File::create(path).map_err(|e| format!("{path}: {e}"))?);
        let mut enc = png::Encoder::new(file, width, height);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().and_then(|mut w| w.write_image_data(&rgb)).map_err(|e| format!("{path}: {e}"))?;
    }

    println!("url          {}", engine.url());
    println!("title        {}", engine.title().unwrap_or_default());
    println!("engine_init  {:.1} ms", t_engine.as_secs_f64() * 1000.0);
    println!("first_frame  {:.1} ms", first_frame.unwrap_or(total).as_secs_f64() * 1000.0);
    println!("settled      {:.1} ms", total.as_secs_f64() * 1000.0);
    println!("paint        {:.2} ms ({width}x{height})", paint_time.as_secs_f64() * 1000.0);
    println!("ink          {ink_pct:.2} %");
    if dump.is_some() {
        println!("characters   {}", text.count);
        print!("{}", text.to_text());
    }
    if let Some(error) = failure {
        return Err(format!("page failed to load: {error}"));
    }
    if first_frame.is_none() {
        return Err("no frame was rendered".into());
    }
    if ink == 0 && text.count == 0 {
        return Err("the rendered frame is blank (no text or images were drawn)".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps(kitty: bool, sixel: bool, iterm: bool) -> Caps {
        Caps { kitty, sixel, iterm, name: String::new(), cell: Some((8, 16)), exact_cell: None }
    }

    #[test]
    fn the_method_picked_never_makes_the_terminal_ask_the_user() {
        use PainterChoice::*;
        // kitty graphics first, sixel second, characters otherwise.
        assert_eq!(pick_painter(Auto, &caps(true, true, true)), Kitty);
        assert_eq!(pick_painter(Auto, &caps(false, true, true)), Sixel);
        assert_eq!(pick_painter(Auto, &caps(false, true, false)), Sixel);
        assert_eq!(pick_painter(Auto, &caps(false, false, false)), Blocks);
        // An iTerm2 with only its inline images gets characters, not a
        // confirmation box per image.
        assert_eq!(pick_painter(Auto, &caps(false, false, true)), Blocks);
        // Pixels need a known cell size.
        let blind = Caps { cell: None, ..caps(true, true, true) };
        assert_eq!(pick_painter(Auto, &blind), Blocks);
        let told = Caps { exact_cell: Some((16, 34)), ..blind };
        assert_eq!(pick_painter(Auto, &told), Kitty);
        // What is asked for is what is used.
        for choice in [Blocks, Kitty, Sixel, Iterm] {
            assert_eq!(pick_painter(choice, &caps(false, false, false)), choice);
        }
    }

    #[test]
    fn the_cell_size_is_the_exact_one_when_the_terminal_states_it() {
        // iTerm2 3.4 at 2x: 120x40 cells of 16x34, margins included in the kernel's size.
        let size = WinSize { cols: 120, rows: 40, xpx: 1940, ypx: 1400 };
        let mut caps = caps(false, true, true);
        assert_eq!(cell_size(size, &caps), (16, 35)); // a pixel too tall
        caps.exact_cell = Some((16, 34));
        assert_eq!(cell_size(size, &caps), (16, 34));
        // The font was zoomed and the answer is stale: trust the kernel until the new one arrives.
        let zoomed = WinSize { cols: 96, rows: 32, xpx: 1940, ypx: 1400 };
        assert_eq!(cell_size(zoomed, &caps), (20, 43));
        // No pixel size from the kernel (some SSH setups): the exact one, then the startup answer.
        let bare = WinSize { cols: 120, rows: 40, xpx: 0, ypx: 0 };
        assert_eq!(cell_size(bare, &caps), (16, 34));
        caps.exact_cell = None;
        assert_eq!(cell_size(bare, &caps), (8, 16));
    }
}
