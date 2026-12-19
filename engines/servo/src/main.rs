//! The full engine: Servo (with JavaScript) rendering in software, driven by
//! `kiss` over a socket that arrives as our standard input.
//!
//! One thread owns Servo. A second thread reads requests from the socket and
//! wakes the first, exactly like Servo's own worker threads do.

mod fonts;
mod text;

use std::cell::{Cell, RefCell};
use std::io::Write;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixStream;
use std::rc::Rc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use dpi::PhysicalSize;
use euclid::{Scale, Vector2D};
use kiss_proto::{Button, FromEngine, Key, Mods, Pointer, ToEngine};
use servo::user_contents::UserStyleSheet;
use servo::{
    Code, DeviceIntPoint, DeviceIntRect, DeviceIntSize, DevicePoint, EmbedderControl, EmbedderControlId,
    EventLoopWaker, ImeEvent, InputEvent, JSValue, KeyState, KeyboardEvent, LoadStatus, Location, Modifiers,
    MouseButton, MouseButtonAction, MouseButtonEvent, MouseMoveEvent, NamedKey, RenderingContext, Scroll,
    ServoBuilder, SoftwareRenderingContext, UserContentManager, WebView, WebViewBuilder,
    WebViewDelegate, WebViewPoint, WebViewVector, WheelDelta, WheelEvent, WheelMode,
};

/// CSS pixels one wheel "line" scrolls.
const WHEEL_LINE_PX: f64 = 40.0;
/// How long to wait before asking a page for its text again after it was not
/// ready to answer, and how often to try before showing the page without it.
const TEXT_RETRY: Duration = Duration::from_millis(60);
/// A terminal gains nothing from more frames a second than this allows.
const FRAME_GAP: Duration = Duration::from_millis(33);
/// A look at the page that finds nothing new doubles the wait before the
/// next one, up to this: a page that keeps announcing frames nobody can see
/// (an animation off screen, or too small for the cell grid) costs little.
const FRAME_GAP_MAX: Duration = Duration::from_millis(250);
/// Looking for text because the picture changed, and finding the same text,
/// is wasted work: after that, such looks are spaced out, from this...
const TEXT_PAUSE_MIN: Duration = Duration::from_millis(250);
/// ...to this, doubling each time. An animation then costs next to nothing.
const TEXT_PAUSE_MAX: Duration = Duration::from_secs(2);
const TEXT_RETRIES: u32 = 25;

enum Event {
    /// Servo has work to do.
    Wake,
    Request(ToEngine),
    /// `kiss` went away.
    Closed,
}

#[derive(Clone)]
struct Waker(Sender<Event>);

impl EventLoopWaker for Waker {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(self.clone())
    }
    fn wake(&self) {
        let _ = self.0.send(Event::Wake);
    }
}

/// What Servo told us since the last look, and the socket to report it on.
struct Delegate {
    out: RefCell<UnixStream>,
    frame_ready: Cell<bool>,
    /// The text field that has the keyboard, if any.
    text_input: Cell<Option<EmbedderControlId>>,
    /// The page's answer to the text script; `None` inside when it could not run.
    page_text: RefCell<Option<Option<JSValue>>>,
    scroll_y: Cell<f64>,
    /// The peer is gone: stop.
    closed: Cell<bool>,
}

impl Delegate {
    fn send(&self, msg: FromEngine) {
        if kiss_proto::send(&mut *self.out.borrow_mut(), &msg.encode()).is_err() {
            self.closed.set(true);
        }
    }

    fn scrolled(&self, y: f64) {
        if y != self.scroll_y.get() {
            self.scroll_y.set(y);
            self.send(FromEngine::Scrolled { y });
        }
    }
}

impl WebViewDelegate for Delegate {
    fn notify_new_frame_ready(&self, _webview: WebView) {
        self.frame_ready.set(true);
    }
    fn notify_url_changed(&self, _webview: WebView, url: url::Url) {
        self.send(FromEngine::Url { url: url.to_string() });
    }
    fn notify_page_title_changed(&self, _webview: WebView, title: Option<String>) {
        self.send(FromEngine::Title { title });
    }
    fn notify_status_text_changed(&self, _webview: WebView, status: Option<String>) {
        self.send(FromEngine::Status { text: status });
    }
    fn notify_load_status_changed(&self, _webview: WebView, status: LoadStatus) {
        let loading = !matches!(status, LoadStatus::Complete | LoadStatus::Stopped);
        self.send(FromEngine::Loading { loading });
    }
    fn notify_animating_changed(&self, _webview: WebView, animating: bool) {
        self.send(FromEngine::Animating { animating });
    }
    fn show_console_message(&self, _webview: WebView, level: servo::ConsoleLogLevel, message: String) {
        if std::env::var_os("KISS_ENGINE_DEBUG").is_some() {
            eprintln!("console {level:?}: {message}");
        }
    }
    fn notify_crashed(&self, _webview: WebView, reason: String, _backtrace: Option<String>) {
        self.send(FromEngine::Failed { reason: format!("the page crashed: {reason}") });
    }
    fn show_embedder_control(&self, _webview: WebView, control: EmbedderControl) {
        // Only text fields matter here: `kiss` then sends keys to the page
        // instead of using them to scroll. Dropping the others dismisses them.
        if let EmbedderControl::InputMethod(input) = control {
            self.text_input.set(Some(input.id()));
            self.send(FromEngine::TextInput { focused: true });
        }
    }
    fn hide_embedder_control(&self, _webview: WebView, id: EmbedderControlId) {
        if self.text_input.get() == Some(id) {
            self.text_input.set(None);
            self.send(FromEngine::TextInput { focused: false });
        }
    }
}

fn modifiers(mods: Mods) -> Modifiers {
    let mut out = Modifiers::empty();
    out.set(Modifiers::SHIFT, mods.shift);
    out.set(Modifiers::ALT, mods.alt);
    out.set(Modifiers::CONTROL, mods.ctrl);
    out
}

/// A terminal key as the DOM `key` and `code` a keyboard would have produced.
fn dom_key(key: Key) -> (servo::Key, Code, bool) {
    use servo::Key as K;
    let named = |n, code| (K::Named(n), code, false);
    match key {
        Key::Char(c) => {
            let code = match c.to_ascii_lowercase() {
                ' ' => Code::Space,
                'a' => Code::KeyA,
                'c' => Code::KeyC,
                'v' => Code::KeyV,
                'x' => Code::KeyX,
                'z' => Code::KeyZ,
                _ => Code::Unidentified,
            };
            (K::Character(c.to_string()), code, false)
        }
        Key::Enter => named(NamedKey::Enter, Code::Enter),
        Key::Tab => named(NamedKey::Tab, Code::Tab),
        Key::BackTab => (K::Named(NamedKey::Tab), Code::Tab, true),
        Key::Backspace => named(NamedKey::Backspace, Code::Backspace),
        Key::Esc => named(NamedKey::Escape, Code::Escape),
        Key::Left => named(NamedKey::ArrowLeft, Code::ArrowLeft),
        Key::Right => named(NamedKey::ArrowRight, Code::ArrowRight),
        Key::Up => named(NamedKey::ArrowUp, Code::ArrowUp),
        Key::Down => named(NamedKey::ArrowDown, Code::ArrowDown),
        Key::Home => named(NamedKey::Home, Code::Home),
        Key::End => named(NamedKey::End, Code::End),
        Key::PageUp => named(NamedKey::PageUp, Code::PageUp),
        Key::PageDown => named(NamedKey::PageDown, Code::PageDown),
        Key::Delete => named(NamedKey::Delete, Code::Delete),
        Key::Insert => named(NamedKey::Insert, Code::Insert),
        Key::F(n) => {
            let key = match n {
                1 => NamedKey::F1,
                2 => NamedKey::F2,
                3 => NamedKey::F3,
                4 => NamedKey::F4,
                5 => NamedKey::F5,
                6 => NamedKey::F6,
                7 => NamedKey::F7,
                8 => NamedKey::F8,
                9 => NamedKey::F9,
                10 => NamedKey::F10,
                11 => NamedKey::F11,
                _ => NamedKey::F12,
            };
            named(key, Code::Unidentified)
        }
    }
}

struct Engine {
    servo: servo::Servo,
    context: Rc<SoftwareRenderingContext>,
    /// Created by the first navigation, so that no blank page is ever reported.
    webview: Option<WebView>,
    delegate: Rc<Delegate>,
    size: (u32, u32),
    scale: f32,
    /// A frame is with `kiss` and has not been drawn yet: hold the next one back.
    in_flight: bool,
    user_content: Rc<UserContentManager>,
    /// Text mode: the size of a terminal cell in CSS pixels, and the
    /// stylesheet that lays text out on that grid.
    text_cell: Option<(f32, f32)>,
    text_sheet: Option<Rc<UserStyleSheet>>,
    /// The text script is running in the page, for this picture.
    text_asked: bool,
    pending: Option<(servo::RgbaImage, Stamp)>,
    /// The last picture sent in text mode.
    sent: Option<Stamp>,
    text_retries: u32,
    retry_at: Option<Instant>,
    /// The wait between two looks at the page, and when the next may happen.
    gap: Duration,
    look_at: Instant,
    /// The text that went out with the last frame.
    runs: Vec<kiss_proto::TextRun>,
    /// Whether the question now with the page insists on a fresh look.
    text_forced: bool,
    /// How long to wait between looks that only a changed picture asks for,
    /// and when the next one may happen.
    text_pause: Duration,
    text_at: Instant,
    /// A frame went out with the text of the one before it.
    text_stale: bool,
    /// Something that can scroll the page happened since the last report.
    scroll_dirty: bool,
}

impl Engine {
    fn point(&self, x: f32, y: f32) -> WebViewPoint {
        WebViewPoint::Device(DevicePoint::new(x, y))
    }

    fn centre(&self) -> WebViewPoint {
        self.point(self.size.0 as f32 / 2.0, self.size.1 as f32 / 2.0)
    }

    fn open(&mut self, url: url::Url) {
        if let Some(webview) = &self.webview {
            return webview.load(url);
        }
        let webview = WebViewBuilder::new(&self.servo, self.context.clone())
            .delegate(self.delegate.clone())
            .hidpi_scale_factor(Scale::new(self.scale))
            .user_content_manager(self.user_content.clone())
            .url(url)
            .build();
        webview.set_focused(true);
        webview.show();
        self.webview = Some(webview);
    }

    fn key(&self, webview: &WebView, key: Key, mods: Mods) {
        let (key, code, shift) = dom_key(key);
        let mut modifiers = modifiers(mods);
        modifiers.set(Modifiers::SHIFT, mods.shift || shift);
        for state in [KeyState::Down, KeyState::Up] {
            let event =
                KeyboardEvent::new_without_event(state, key.clone(), code, Location::Standard, modifiers, false, false);
            webview.notify_input_event(InputEvent::Keyboard(event));
        }
    }

    fn handle(&mut self, request: ToEngine) {
        match request {
            ToEngine::Hello { .. } | ToEngine::Quit => return,
            ToEngine::FrameDone => return self.in_flight = false,
            _ => {}
        }
        // Something was asked of the page: show what comes of it at once.
        (self.gap, self.look_at) = (FRAME_GAP, Instant::now());
        match request {
            ToEngine::Hello { .. } | ToEngine::Quit | ToEngine::FrameDone => {}
            ToEngine::Resize { width, height, scale, text_cell } => {
                let (width, height) = (width.max(1), height.max(1));
                self.size = (width, height);
                self.scale = scale;
                let text_cell = text_cell.map(|(w, h)| (w as f32 / scale, h as f32 / scale));
                if text_cell != self.text_cell {
                    self.text_cell = text_cell;
                    if let Some(old) = self.text_sheet.take() {
                        self.user_content.remove_stylesheet(old);
                    }
                    if let Some((w, h)) = text_cell {
                        let sheet = Rc::new(UserStyleSheet::new(
                            text::stylesheet(w, h),
                            url::Url::parse("about:kiss-text").expect("url"),
                        ));
                        self.user_content.add_stylesheet(sheet.clone());
                        self.text_sheet = Some(sheet);
                    }
                }
                match &self.webview {
                    Some(webview) => {
                        webview.set_hidpi_scale_factor(Scale::new(scale));
                        webview.resize(PhysicalSize::new(width, height));
                    }
                    None => self.context.resize(PhysicalSize::new(width, height)),
                }
                return;
            }
            ToEngine::Navigate { url } => {
                return match url::Url::parse(&url) {
                    Ok(url) => self.open(url),
                    Err(e) => self.delegate.send(FromEngine::Failed { reason: format!("{url}: {e}") }),
                };
            }
            _ => {}
        }
        // Everything else acts on a page.
        let Some(webview) = self.webview.clone() else { return };
        self.scroll_dirty = true;
        match request {
            ToEngine::Hello { .. }
            | ToEngine::Quit
            | ToEngine::FrameDone
            | ToEngine::Resize { .. }
            | ToEngine::Navigate { .. } => {}
            ToEngine::Pointer { kind, x, y, mods: _ } => {
                let point = self.point(x, y);
                let button = |b| match b {
                    Button::Left => MouseButton::Primary,
                    Button::Middle => MouseButton::Auxiliary,
                    Button::Right => MouseButton::Secondary,
                };
                let event = match kind {
                    Pointer::Move => InputEvent::MouseMove(MouseMoveEvent::new(point)),
                    Pointer::Down(b) => {
                        InputEvent::MouseButton(MouseButtonEvent::new(MouseButtonAction::Down, button(b), point))
                    }
                    Pointer::Up(b) => {
                        InputEvent::MouseButton(MouseButtonEvent::new(MouseButtonAction::Up, button(b), point))
                    }
                };
                webview.notify_input_event(event);
            }
            ToEngine::Wheel { dx, dy, x, y } => {
                // Servo scrolls by the wheel delta in device pixels unless the page cancels the event.
                let px = WHEEL_LINE_PX * self.scale as f64;
                let delta = WheelDelta { x: dx * px, y: dy * px, z: 0.0, mode: WheelMode::DeltaPixel };
                let event = WheelEvent::new(delta, self.point(x, y), Modifiers::empty());
                webview.notify_input_event(InputEvent::Wheel(event));
            }
            ToEngine::Key { key, mods } => self.key(&webview, key, mods),
            ToEngine::Paste { text } => {
                webview.notify_input_event(InputEvent::Ime(ImeEvent::Commit(text)));
            }
            ToEngine::ScrollBy { dx, dy } => {
                let delta = WebViewVector::Page(Vector2D::new(dx as f32, dy as f32));
                webview.notify_scroll_event(Scroll::Delta(delta), self.centre());
            }
            ToEngine::ScrollTo { y } => {
                if y <= 0.0 {
                    webview.notify_scroll_event(Scroll::Start, self.centre());
                } else {
                    webview.evaluate_javascript(format!("window.scrollTo(window.scrollX, {y})"), |_| {});
                }
            }
        }
    }

    /// Run `script` in the page; its result lands in the delegate.
    fn ask(&self, webview: &WebView, script: String) {
        let delegate = self.delegate.clone();
        webview.evaluate_javascript(script, move |result| {
            if let (Err(error), true) = (&result, std::env::var_os("KISS_ENGINE_DEBUG").is_some()) {
                eprintln!("script: {error:?}");
            }
            *delegate.page_text.borrow_mut() = Some(result.ok());
        });
    }

    /// Paint and ship a frame if there is a new one and `kiss` is ready for it.
    fn deliver_frame(&mut self) {
        if self.retry_at.is_some_and(|at| Instant::now() >= at) {
            self.retry_at = None;
            self.delegate.frame_ready.set(true);
        }
        if self.text_cell.is_none() {
            (self.text_asked, self.pending, self.text_stale) = (false, None, false);
        }
        // Time to look again at text that was assumed not to have moved.
        if self.text_stale && Instant::now() >= self.text_at {
            self.delegate.frame_ready.set(true);
        }
        // Either a new frame was announced, or the page's text for the one
        // already captured may have arrived.
        if self.in_flight || self.retry_at.is_some() || !(self.text_asked || self.delegate.frame_ready.get()) {
            return;
        }
        if !self.text_asked && Instant::now() < self.look_at {
            return;
        }
        let Some(webview) = self.webview.clone() else { return };

        // In text mode the picture is taken first, then the page is asked
        // where its text is. Asking disturbs the page (see text.js) and makes
        // Servo announce one more frame; that one, and any other where neither
        // the pixels nor the text changed, is not sent.
        if let Some((cell_w, cell_h)) = self.text_cell {
            if !self.text_asked {
                self.delegate.frame_ready.set(false);
                let Some(image) = self.capture(&webview) else { return };
                let stamp = (fingerprint(image.as_raw()), image.width(), image.height(), self.text_cell);
                // A changed picture is a reason to look at the text again
                // (a menu that opens on hover changes no element), but not
                // for every frame of an animation.
                let force = (self.text_stale || self.sent != Some(stamp)) && Instant::now() >= self.text_at;
                self.pending = Some((image, stamp));
                self.text_asked = true;
                self.text_forced = force;
                return self.ask(&webview, text::script(cell_w, cell_h, force));
            }
            let Some(answer) = self.delegate.page_text.borrow_mut().take() else { return };
            self.text_asked = false;
            let Some((image, stamp)) = self.pending.take() else { return };
            let Some(page) = answer.as_ref().map(text::parse) else {
                // Typically a page that is still loading. Without its text a
                // frame is mostly blank, so try again shortly.
                if self.text_retries < TEXT_RETRIES {
                    self.text_retries += 1;
                    self.retry_at = Some(Instant::now() + TEXT_RETRY);
                    return;
                }
                self.text_retries = 0;
                self.runs.clear();
                return self.send_frame(image, stamp, Vec::new());
            };
            if std::env::var_os("KISS_ENGINE_DEBUG").is_some() {
                eprintln!(
                    "text: font_works={} unchanged={} runs={} took={:.1}ms",
                    page.font_works,
                    page.unchanged,
                    page.runs.len(),
                    page.took
                );
                for run in page.runs.iter().take(12) {
                    eprintln!("  {:>3},{:<3} {:?}", run.col, run.row, run.text);
                }
            }
            self.text_retries = 0;
            self.scroll_dirty = false;
            self.delegate.scrolled(page.scroll_y);
            let same_picture = self.sent == Some(stamp);
            if page.unchanged {
                self.looked(!same_picture);
                if !same_picture {
                    // An animation, most likely: the text is where it was.
                    self.text_stale = true;
                    self.send_frame(image, stamp, self.runs.clone());
                }
                return;
            }
            // Without the cell font the text is in the picture already.
            let runs = if page.font_works { page.runs } else { Vec::new() };
            let same_text = runs == self.runs;
            self.text_pause = match (self.text_forced, same_text) {
                (true, true) => (self.text_pause * 2).clamp(TEXT_PAUSE_MIN, TEXT_PAUSE_MAX),
                _ => Duration::ZERO,
            };
            self.text_at = Instant::now() + self.text_pause;
            self.text_stale = false;
            self.looked(!(same_picture && same_text));
            if same_picture && same_text {
                return;
            }
            self.runs = runs.clone();
            return self.send_frame(image, stamp, runs);
        }

        if self.scroll_dirty {
            if let Some(Some(JSValue::Number(y))) = self.delegate.page_text.borrow_mut().take() {
                self.delegate.scrolled(y);
            }
            self.scroll_dirty = false;
            self.ask(&webview, "window.scrollY".into());
        }
        self.delegate.frame_ready.set(false);
        let Some(image) = self.capture(&webview) else { return };
        // Servo announces frames that are no different from the last one.
        let stamp = (fingerprint(image.as_raw()), image.width(), image.height(), None);
        let new = self.sent != Some(stamp);
        self.looked(new);
        if new {
            self.send_frame(image, stamp, Vec::new());
        }
    }

    /// Note whether a look at the page found something `new`, and from that
    /// when to look next.
    fn looked(&mut self, new: bool) {
        self.gap = if new { FRAME_GAP } else { (self.gap * 2).min(FRAME_GAP_MAX) };
        self.look_at = Instant::now() + self.gap;
    }

    /// When to wake up if nothing else happens first.
    fn timer(&self) -> Option<Instant> {
        if self.in_flight || self.text_asked {
            return None;
        }
        [
            self.retry_at,
            self.text_stale.then_some(self.text_at),
            (self.retry_at.is_none() && self.delegate.frame_ready.get()).then_some(self.look_at),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn capture(&self, webview: &WebView) -> Option<servo::RgbaImage> {
        webview.paint();
        let (width, height) = self.size;
        let rect =
            DeviceIntRect::from_origin_and_size(DeviceIntPoint::new(0, 0), DeviceIntSize::new(width as i32, height as i32));
        self.context.read_to_image(rect)
    }

    fn send_frame(&mut self, image: servo::RgbaImage, stamp: Stamp, runs: Vec<kiss_proto::TextRun>) {
        let (width, height) = (image.width(), image.height());
        self.sent = Some(stamp);
        self.delegate.send(FromEngine::Frame { width, height, rgba: image.into_raw(), text: runs });
        self.in_flight = true;
    }
}

/// What tells one picture from the next: its pixels (hashed), size and text grid.
type Stamp = (u64, u32, u32, Option<(f32, f32)>);

/// FNV-1a over the pixels, eight bytes at a time.
fn fingerprint(pixels: &[u8]) -> u64 {
    let mut hash = 0xcbf29ce484222325u64;
    let mut chunks = pixels.chunks_exact(8);
    for chunk in &mut chunks {
        hash = (hash ^ u64::from_le_bytes(chunk.try_into().unwrap())).wrapping_mul(0x100000001b3);
    }
    for byte in chunks.remainder() {
        hash = (hash ^ *byte as u64).wrapping_mul(0x100000001b3);
    }
    hash
}


fn main() {
    if let Some(arg) = std::env::args().nth(1) {
        match arg.as_str() {
            "-V" | "--version" => println!("kiss-engine-servo {} (protocol {})", env!("CARGO_PKG_VERSION"), kiss_proto::VERSION),
            _ => eprintln!("kiss-engine-servo is started by `kiss --full`; it is not meant to be run by hand."),
        }
        return;
    }

    let debug = std::env::var_os("KISS_ENGINE_DEBUG").is_some();
    let started = Instant::now();
    // Where a helper that never shows a page got to (with KISS_ENGINE_LOG).
    let step = |what: &str| {
        if debug {
            eprintln!("[{:>6.1} ms] {what}", started.elapsed().as_secs_f64() * 1000.0);
        }
    };
    fonts::install(&text::FACES);
    step("fonts registered");

    // Our standard input is one end of a socket pair. Take it over, and point
    // fd 0 at nothing so that no library reads our protocol by accident.
    let Ok(owned) = std::io::stdin().as_fd().try_clone_to_owned() else { return };
    let socket = UnixStream::from(owned);
    if socket.peer_addr().is_err() {
        eprintln!("kiss-engine-servo is started by `kiss --full`; it is not meant to be run by hand.");
        std::process::exit(2);
    }
    if let Ok(null) = std::fs::File::open("/dev/null") {
        unsafe { libc_dup2(null.as_raw_fd(), 0) };
    }

    let (tx, rx) = mpsc::channel::<Event>();
    let mut reader = socket.try_clone().expect("socket");
    let requests = tx.clone();
    std::thread::spawn(move || {
        loop {
            match ToEngine::read(&mut reader) {
                Ok(ToEngine::Quit) | Err(_) => break,
                Ok(request) => {
                    if requests.send(Event::Request(request)).is_err() {
                        return;
                    }
                }
            }
        }
        let _ = requests.send(Event::Closed);
    });

    let delegate = Rc::new(Delegate {
        out: RefCell::new(socket),
        frame_ready: Cell::new(false),
        text_input: Cell::new(None),
        page_text: RefCell::new(None),
        scroll_y: Cell::new(0.0),
        closed: Cell::new(false),
    });

    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let context = match SoftwareRenderingContext::new(PhysicalSize::new(16, 16)) {
        Ok(context) => Rc::new(context),
        Err(e) => {
            delegate.send(FromEngine::Failed {
                reason: format!("no software OpenGL on this machine ({e:?}); on Linux install Mesa (libEGL and libGL)"),
            });
            return;
        }
    };
    let _ = context.make_current();
    step("software OpenGL context ready");
    let servo = ServoBuilder::default().event_loop_waker(Box::new(Waker(tx))).build();
    step("Servo started");
    delegate.send(FromEngine::Hello {
        version: kiss_proto::VERSION,
        engine: format!("servo {}", env!("CARGO_PKG_VERSION")),
    });

    let user_content = Rc::new(UserContentManager::new(&servo));
    let mut engine = Engine {
        servo,
        context,
        webview: None,
        delegate: delegate.clone(),
        size: (16, 16),
        scale: 1.0,
        in_flight: false,
        user_content,
        text_cell: None,
        text_sheet: None,
        text_asked: false,
        pending: None,
        sent: None,
        text_retries: 0,
        retry_at: None,
        gap: FRAME_GAP,
        look_at: Instant::now(),
        runs: Vec::new(),
        text_forced: false,
        text_pause: Duration::ZERO,
        text_at: Instant::now(),
        text_stale: false,
        scroll_dirty: false,
    };
    'run: loop {
        // Sleep until Servo or `kiss` has something; the timeout only guards
        // against a lost wake-up.
        let wait = match engine.timer() {
            Some(at) => at.saturating_duration_since(Instant::now()),
            None => Duration::from_secs(1),
        };
        let mut next = match rx.recv_timeout(wait) {
            Ok(event) => Some(event),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        while let Some(event) = next {
            match event {
                Event::Wake => {}
                Event::Request(request) => engine.handle(request),
                Event::Closed => break 'run,
            }
            next = rx.try_recv().ok();
        }
        engine.servo.spin_event_loop();
        engine.deliver_frame();
        if delegate.closed.get() {
            break;
        }
    }
    let _ = std::io::stderr().flush();
    // Servo's orderly shutdown takes a while and there is nothing to save.
    std::process::exit(0);
}

unsafe extern "C" {
    #[link_name = "dup2"]
    fn libc_dup2(from: i32, to: i32) -> i32;
}
