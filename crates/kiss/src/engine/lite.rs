//! Light engine: Blitz (Stylo CSS, Taffy layout, Parley text, vello_cpu raster).
//! Pure CPU, in-process, no JavaScript.

use std::sync::Arc;
use std::time::Instant;

use anyrender::ImageRenderer;
use anyrender_vello_cpu::VelloCpuImageRenderer;
use atomic_refcell::AtomicRefCell;
use blitz_dom::{Document, DocumentConfig, FontContext, UserAgentStylesheet, local_name};
use blitz_html::{HtmlDocument, HtmlProvider};
use blitz_traits::events::{
    BlitzKeyEvent, BlitzPointerEvent, BlitzPointerId, BlitzWheelDelta, BlitzWheelEvent, BlitzWheelPhase,
    BlitzWheelSource, KeyState, MouseEventButton, MouseEventButtons, PointerCoords, PointerDetails, UiEvent,
    UiEventData,
};
use blitz_traits::navigation::{NavigationOptions, NavigationProvider};
use blitz_traits::net::Request;
use blitz_traits::shell::{ColorScheme, ShellProvider, Viewport};
use blitz_traits::time::Timestamp;
use keyboard_types::{Code, Key as KbKey, Location, Modifiers, NamedKey};
use parley::fontique::{Blob, Collection, CollectionOptions, GenericFamily, SourceCache};
use smol_str::SmolStr;

use super::net::{Net, Page, message_page};
use super::text::{self, GlyphChars, TextScene};
use super::{Engine, EngineMsg, Handled, Pointer};
use crate::paint::TextGrid;
use crate::term::input::{Button, Key, Mods};

type Send_ = Arc<dyn Fn(EngineMsg) + Send + Sync>;

struct Nav(Send_);
impl NavigationProvider for Nav {
    fn navigate_to(&self, options: NavigationOptions) {
        (self.0)(EngineMsg::Navigate(Box::new(options)));
    }
}

struct Shell(Send_);
impl ShellProvider for Shell {
    fn request_redraw(&self) {
        (self.0)(EngineMsg::Wake);
    }
}

/// Where to scroll once the page is tall enough. Layout is incomplete until
/// the stylesheets arrive, so this is retried on every frame until it sticks.
enum Restore {
    Y(f64),
    Fragment(String),
}

/// System fonts plus a bundled fallback, built once and cloned per document.
fn font_context() -> FontContext {
    let mut ctx = FontContext {
        source_cache: SourceCache::new_shared(),
        collection: Collection::new(CollectionOptions { shared: false, system_fonts: true }),
    };
    let mut register = |bytes: &'static [u8]| -> Vec<parley::fontique::FamilyId> {
        ctx.collection.register_fonts(Blob::new(Arc::new(bytes) as _), None).into_iter().map(|(id, _)| id).collect()
    };
    register(blitz_dom::BULLET_FONT);
    let mut sans = register(dejavu::sans::regular());
    sans.extend(register(dejavu::sans::bold()));
    let mut mono = register(dejavu::sans_mono::regular());
    mono.extend(register(dejavu::sans_mono::bold()));
    mono.dedup();
    sans.dedup();
    // Our registrations are consulted before the system's, so only step in
    // where the system offers nothing (a server with no fonts installed still
    // renders text; a desktop keeps its own fonts).
    let mut fill = |generic: GenericFamily, families: &[parley::fontique::FamilyId]| {
        if ctx.collection.generic_families(generic).next().is_none() {
            ctx.collection.append_generic_families(generic, families.iter().copied());
        }
    };
    for generic in [
        GenericFamily::SansSerif,
        GenericFamily::Serif,
        GenericFamily::SystemUi,
        GenericFamily::UiSansSerif,
        GenericFamily::UiSerif,
        GenericFamily::Cursive,
        GenericFamily::Fantasy,
    ] {
        fill(generic, &sans);
    }
    for generic in [GenericFamily::Monospace, GenericFamily::UiMonospace] {
        fill(generic, &mono);
    }
    ctx
}

pub struct Lite {
    _rt: tokio::runtime::Runtime,
    fonts: FontContext,
    restore: Option<Restore>,
    net: Arc<Net>,
    send: Send_,
    doc: Option<HtmlDocument>,
    renderer: VelloCpuImageRenderer,
    size: (u32, u32),
    scale: f32,
    t0: Instant,
    buttons: MouseEventButtons,
    active: Arc<AtomicRefCell<Vec<BlitzPointerEvent>>>,
    seq: u64,
    url: String,
    loading: bool,
    /// Frame pixels per terminal cell when text is drawn by the terminal.
    text_cell: Option<(u32, u32)>,
    text_sheet: Option<UserAgentStylesheet>,
    glyph_chars: GlyphChars,
}

impl Lite {
    pub fn new(send: Send_, width: u32, height: u32, scale: f32) -> Self {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("kiss-net")
            .enable_all()
            .build()
            .expect("failed to start network runtime");
        let wake_send = send.clone();
        let net = Arc::new(Net::new(rt.handle().clone(), Arc::new(move || wake_send(EngineMsg::Wake))));
        Self {
            _rt: rt,
            fonts: font_context(),
            restore: None,
            net,
            send,
            doc: None,
            renderer: VelloCpuImageRenderer::new(width.max(1), height.max(1)),
            size: (width.max(1), height.max(1)),
            scale,
            t0: Instant::now(),
            buttons: MouseEventButtons::None,
            active: Default::default(),
            seq: 0,
            url: String::new(),
            loading: false,
            text_cell: None,
            text_sheet: None,
            glyph_chars: GlyphChars::default(),
        }
    }

    fn now(&self) -> Timestamp {
        Timestamp::from_duration(self.t0.elapsed())
    }

    fn viewport(&self) -> Viewport {
        Viewport::new(self.size.0, self.size.1, self.scale, ColorScheme::Light)
    }

    fn show(&mut self, url: &str, html: &str) {
        let doc = HtmlDocument::from_html(
            html,
            DocumentConfig {
                viewport: Some(self.viewport()),
                base_url: Some(url.to_string()),
                net_provider: Some(self.net.clone()),
                navigation_provider: Some(Arc::new(Nav(self.send.clone()))),
                shell_provider: Some(Arc::new(Shell(self.send.clone()))),
                html_parser_provider: Some(Arc::new(HtmlProvider)),
                font_ctx: Some(self.fonts.clone()),
                ua_stylesheets: std::iter::once(UserAgentStylesheet::default_sheet())
                    .chain(self.text_sheet.clone())
                    .collect(),
                ..Default::default()
            },
        );
        self.doc = Some(doc);
        self.url = url.to_string();
        self.buttons = MouseEventButtons::None;
        self.restore = url::Url::parse(url)
            .ok()
            .and_then(|u| u.fragment().filter(|f| !f.is_empty()).map(|f| Restore::Fragment(f.to_owned())));
    }

    /// Try to apply a pending scroll restore. Call with layout resolved.
    fn apply_restore(&mut self) {
        let Some(doc) = self.doc.as_mut() else { return };
        let done = match &self.restore {
            None => return,
            Some(Restore::Y(y)) => {
                let current = doc.viewport_scroll().y;
                doc.scroll_viewport_by(0.0, current - *y);
                (doc.viewport_scroll().y - *y).abs() < 1.0
            }
            Some(Restore::Fragment(fragment)) => doc.scroll_to_fragment(fragment),
        };
        // Give up once nothing that affects layout is still loading.
        if done || !doc.has_pending_critical_resources() {
            self.restore = None;
        }
    }

    fn coords(&self, x: f32, y: f32) -> PointerCoords {
        let scale = self.scale.max(0.01);
        let (cx, cy) = (x / scale, y / scale);
        let (sx, sy) = self.doc.as_ref().map(|d| d.viewport_scroll()).map(|p| (p.x, p.y)).unwrap_or((0.0, 0.0));
        PointerCoords {
            screen_x: cx,
            screen_y: cy,
            client_x: cx,
            client_y: cy,
            page_x: cx + sx as f32,
            page_y: cy + sy as f32,
        }
    }

    fn ui(&mut self, data: UiEventData) {
        let now = self.now();
        if let Some(doc) = self.doc.as_mut() {
            doc.handle_ui_event(UiEvent::new(data, now));
        }
    }

    pub fn load(&mut self, request: Request) {
        self.seq += 1;
        self.loading = true;
        let (seq, send) = (self.seq, self.send.clone());
        self.net.load_page(request, move |result| send(EngineMsg::Page { seq, result }));
    }
}

fn modifiers(m: Mods) -> Modifiers {
    let mut out = Modifiers::empty();
    if m.shift {
        out |= Modifiers::SHIFT;
    }
    if m.alt {
        out |= Modifiers::ALT;
    }
    if m.ctrl {
        out |= Modifiers::CONTROL;
    }
    out
}

fn button(b: Button) -> MouseEventButton {
    match b {
        Button::Left => MouseEventButton::Main,
        Button::Middle => MouseEventButton::Auxiliary,
        Button::Right => MouseEventButton::Secondary,
    }
}

fn kb_key(key: Key) -> (KbKey, Code, Option<SmolStr>) {
    let named = |n: NamedKey, c: Code| (KbKey::Named(n), c, None);
    match key {
        Key::Char(c) => {
            let s = c.to_string();
            let text = (!c.is_control()).then(|| SmolStr::new(&s));
            (KbKey::Character(s), Code::Unidentified, text)
        }
        Key::Enter => named(NamedKey::Enter, Code::Enter),
        Key::Tab | Key::BackTab => named(NamedKey::Tab, Code::Tab),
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
        Key::F(_) => named(NamedKey::Unidentified, Code::Unidentified),
    }
}

impl Engine for Lite {
    fn navigate(&mut self, url: url::Url) {
        self.load(Request::get(url));
    }

    fn follow(&mut self, options: Box<NavigationOptions>) {
        let mut request = Request::get(options.url);
        request.method = options.method;
        request.content_type = options.content_type;
        request.body = options.document_resource;
        self.load(request);
    }

    fn scroll_to_fragment(&mut self, fragment: &str) -> bool {
        let now = self.now();
        match self.doc.as_mut() {
            Some(doc) => {
                doc.resolve_and_settle(now, None);
                doc.scroll_to_fragment(fragment)
            }
            None => false,
        }
    }

    fn handle(&mut self, msg: EngineMsg) -> Handled {
        match msg {
            EngineMsg::Wake | EngineMsg::Remote(_) => Handled::None,
            EngineMsg::Navigate(options) => Handled::WantsNavigate(options),
            EngineMsg::Page { seq, result } => {
                if seq != self.seq {
                    return Handled::None; // superseded by a newer navigation
                }
                self.loading = false;
                match result {
                    Ok(Page { url, html }) => {
                        self.show(&url, &html);
                        Handled::PageShown(url)
                    }
                    Err(error) => {
                        let url = self.url.clone();
                        self.show(&url, &message_page("This page could not be loaded", &error));
                        Handled::PageFailed(error)
                    }
                }
            }
        }
    }

    fn resize(&mut self, width: u32, height: u32, scale: f32, text_cell: Option<(u32, u32)>) {
        self.size = (width.max(1), height.max(1));
        self.renderer.resize(self.size.0, self.size.1);
        // The text grid depends on how many CSS pixels one cell covers.
        if text_cell != self.text_cell || (text_cell.is_some() && scale != self.scale) {
            let old = self.text_sheet.take();
            self.text_sheet = text_cell.map(|(w, h)| {
                let scale = scale.max(0.01);
                UserAgentStylesheet::parse(&text::stylesheet(w as f32 / scale, h as f32 / scale))
            });
            if let Some(doc) = self.doc.as_mut() {
                if let Some(old) = old {
                    doc.remove_user_agent_stylesheet(&old);
                }
                if let Some(new) = self.text_sheet.clone() {
                    doc.add_user_agent_stylesheet(new);
                }
            }
        }
        self.text_cell = text_cell;
        self.scale = scale;
        let viewport = self.viewport();
        if let Some(doc) = self.doc.as_mut() {
            doc.set_viewport(viewport);
        }
    }

    fn tick(&mut self) {
        if let Some(doc) = self.doc.as_mut() {
            doc.handle_messages();
            doc.poll(None);
        }
    }

    fn paint(&mut self, rgba: &mut [u8], text: Option<&mut TextGrid>) {
        let (w, h) = self.size;
        debug_assert_eq!(rgba.len(), (w * h * 4) as usize);
        let now = self.now();
        match self.doc.as_mut() {
            Some(_) => {
                self.doc.as_mut().unwrap().resolve_and_settle(now, None);
                if self.restore.is_some() {
                    self.apply_restore();
                    self.doc.as_mut().unwrap().resolve_and_settle(now, None);
                }
                let doc = self.doc.as_mut().unwrap();
                rgba.fill(0);
                match (text, self.text_cell) {
                    (Some(grid), Some(cell)) => {
                        grid.reset(w, h, cell);
                        let chars = &mut self.glyph_chars;
                        self.renderer.render(
                            |scene| {
                                let mut scene = TextScene::new(scene, grid, chars);
                                blitz_paint::paint_scene(&mut scene, doc, 1.0, w, h, 0, 0)
                            },
                            rgba,
                        );
                    }
                    (text, _) => {
                        if let Some(grid) = text {
                            grid.reset(0, 0, (1, 1));
                        }
                        self.renderer.render(|scene| blitz_paint::paint_scene(scene, doc, 1.0, w, h, 0, 0), rgba);
                    }
                }
            }
            None => {
                rgba.fill(255);
                if let Some(grid) = text {
                    grid.reset(0, 0, (1, 1));
                }
            }
        }
    }

    fn is_animating(&self) -> bool {
        self.doc.as_ref().is_some_and(|d| d.is_animating())
    }

    fn pointer(&mut self, kind: Pointer, x: f32, y: f32, mods: Mods) {
        let coords = self.coords(x, y);
        let (btn, pressed) = match kind {
            Pointer::Move => (MouseEventButton::default(), None),
            Pointer::Down(b) => (button(b), Some(true)),
            Pointer::Up(b) => (button(b), Some(false)),
        };
        match pressed {
            Some(true) => self.buttons |= btn.into(),
            Some(false) => self.buttons.remove(btn.into()),
            None => {}
        }
        let event = BlitzPointerEvent {
            id: BlitzPointerId::mouse(),
            is_primary: true,
            coords,
            button: btn,
            buttons: self.buttons,
            mods: modifiers(mods),
            details: PointerDetails::default(),
            element: Default::default(),
            active_pointers: self.active.clone(),
        };
        self.ui(match pressed {
            None => UiEventData::PointerMove(event),
            Some(true) => UiEventData::PointerDown(event),
            Some(false) => UiEventData::PointerUp(event),
        });
    }

    fn wheel(&mut self, lines_x: f64, lines_y: f64, x: f32, y: f32) {
        self.restore = None;
        let event = BlitzWheelEvent {
            delta: BlitzWheelDelta::Lines(lines_x, lines_y),
            phase: BlitzWheelPhase::Moved,
            source: BlitzWheelSource::Wheel,
            coords: self.coords(x, y),
            buttons: self.buttons,
            mods: Modifiers::empty(),
            element: Default::default(),
        };
        self.ui(UiEventData::Wheel(event));
    }

    fn key(&mut self, key: Key, mods: Mods) {
        let (kb, code, text) = kb_key(key);
        let mut m = modifiers(mods);
        if key == Key::BackTab {
            m |= Modifiers::SHIFT;
        }
        let event = |state| BlitzKeyEvent {
            key: kb.clone(),
            code,
            modifiers: m,
            location: Location::Standard,
            is_auto_repeating: false,
            is_composing: false,
            state,
            text: text.clone(),
        };
        self.ui(UiEventData::KeyDown(event(KeyState::Pressed)));
        self.ui(UiEventData::KeyUp(event(KeyState::Released)));
    }

    fn paste(&mut self, text: String) {
        self.ui(UiEventData::Paste(text));
    }

    fn scroll_by(&mut self, dx: f64, dy: f64) {
        self.restore = None;
        if let Some(doc) = self.doc.as_mut() {
            // Blitz takes a wheel-style delta (positive moves the content down,
            // i.e. scrolls up); ours is "how far down the page to move".
            doc.scroll_viewport_by(-dx, -dy);
        }
    }

    fn scroll_to(&mut self, y: f64) {
        let now = self.now();
        if let Some(doc) = self.doc.as_mut() {
            doc.resolve_and_settle(now, None);
        }
        self.restore = Some(Restore::Y(y.max(0.0)));
        self.apply_restore();
    }

    fn scroll_y(&self) -> f64 {
        self.doc.as_ref().map(|d| d.viewport_scroll().y).unwrap_or(0.0)
    }

    fn page_height(&self) -> f64 {
        self.size.1 as f64 / self.scale.max(0.01) as f64
    }

    fn focus_next(&mut self, backwards: bool) {
        if let Some(doc) = self.doc.as_mut() {
            if backwards {
                doc.focus_prev_node();
            } else {
                doc.focus_next_node();
            }
        }
    }

    fn text_input_focused(&self) -> bool {
        let Some(doc) = self.doc.as_ref() else { return false };
        doc.get_focussed_node_id()
            .and_then(|id| doc.get_node(id))
            .and_then(|node| node.element_data())
            .is_some_and(|el| el.text_input_data().is_some())
    }

    fn url(&self) -> &str {
        &self.url
    }

    fn title(&self) -> Option<String> {
        let doc = self.doc.as_ref()?;
        let title = doc.find_title_node()?.text_content();
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        (!title.is_empty()).then_some(title)
    }

    fn loading(&self) -> bool {
        self.loading
    }

    fn hovered_link(&self) -> Option<String> {
        let doc = self.doc.as_ref()?;
        let mut id = doc.get_hover_node_id();
        while let Some(node) = id.and_then(|id| doc.get_node(id)) {
            if let Some(el) = node.element_data() {
                if el.name.local == local_name!("a") {
                    let href = el.attr(local_name!("href"))?;
                    return Some(doc.base_url().join(href).map(|u| u.to_string()).unwrap_or_else(|_| href.to_string()));
                }
            }
            id = node.parent;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const PAGE: &str = "<!doctype html><html><head><title> Test  page </title></head>\
        <body style=\"margin:0\"><a href=\"/next\" style=\"display:block;width:200px;height:40px\">go</a>\
        <div style=\"height:3000px\"></div><a id=\"end\" href=\"#end\">end</a></body></html>";

    fn engine() -> (Lite, Arc<Mutex<Vec<String>>>) {
        let log: Arc<Mutex<Vec<String>>> = Default::default();
        let sink = log.clone();
        let send: Send_ = Arc::new(move |msg| {
            let text = match msg {
                EngineMsg::Wake => "wake".to_string(),
                EngineMsg::Page { .. } => "page".to_string(),
                EngineMsg::Navigate(options) => format!("navigate {}", options.url),
                EngineMsg::Remote(_) => "remote".to_string(),
            };
            sink.lock().unwrap().push(text);
        });
        let mut lite = Lite::new(send, 400, 300, 1.0);
        lite.show("https://example.test/start", PAGE);
        let mut frame = vec![0u8; 400 * 300 * 4];
        lite.paint(&mut frame, None);
        (lite, log)
    }

    fn navigations(log: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
        log.lock().unwrap().iter().filter(|m| m.starts_with("navigate")).cloned().collect()
    }

    #[test]
    fn title_is_trimmed() {
        let (lite, _) = engine();
        assert_eq!(lite.title().as_deref(), Some("Test page"));
    }

    #[test]
    fn paints_opaque_pixels() {
        let (mut lite, _) = engine();
        let mut frame = vec![0u8; 400 * 300 * 4];
        lite.paint(&mut frame, None);
        // The link text is drawn in the top-left corner: something there is not white.
        let has_ink = frame.chunks_exact(4).take(400 * 40).any(|p| p[3] > 0 && (p[0] < 200 || p[1] < 200));
        assert!(has_ink, "expected link text to be painted");
    }

    #[test]
    fn clicking_a_link_asks_to_navigate() {
        let (mut lite, log) = engine();
        lite.pointer(Pointer::Move, 20.0, 10.0, Mods::NONE);
        assert_eq!(lite.hovered_link().as_deref(), Some("https://example.test/next"));
        lite.pointer(Pointer::Down(Button::Left), 20.0, 10.0, Mods::NONE);
        lite.pointer(Pointer::Up(Button::Left), 20.0, 10.0, Mods::NONE);
        lite.tick();
        assert_eq!(navigations(&log), vec!["navigate https://example.test/next"]);
    }

    #[test]
    fn scrolling_moves_down_and_clamps() {
        let (mut lite, _) = engine();
        assert_eq!(lite.scroll_y(), 0.0);
        lite.scroll_by(0.0, 100.0);
        assert_eq!(lite.scroll_y(), 100.0);
        lite.scroll_by(0.0, -500.0);
        assert_eq!(lite.scroll_y(), 0.0);
        lite.wheel(0.0, -3.0, 10.0, 10.0);
        assert!(lite.scroll_y() > 0.0, "wheel down must scroll down");
        lite.scroll_to(250.0);
        assert_eq!(lite.scroll_y(), 250.0);
        lite.scroll_by(0.0, 1e9);
        let bottom = lite.scroll_y();
        assert!(bottom > 2500.0 && bottom < 3200.0, "clamped at the end of the page, got {bottom}");
    }

    #[test]
    fn fragment_scrolls_to_the_anchor() {
        let (mut lite, _) = engine();
        assert!(lite.scroll_to_fragment("end"));
        assert!(lite.scroll_y() > 2500.0);
        assert!(!lite.scroll_to_fragment("missing"));
    }

    /// A page laid out for a block-mode terminal: 2x4 frame pixels per cell.
    fn text_engine(html: &str, cols: u32, rows: u32, scale: f32) -> (Lite, TextGrid) {
        let send: Send_ = Arc::new(|_| {});
        let mut lite = Lite::new(send, 1, 1, 1.0);
        lite.resize(cols * 2, rows * 4, scale, Some((2, 4)));
        lite.show("https://example.test/", html);
        let mut grid = TextGrid::default();
        let mut frame = vec![0u8; (cols * 2 * rows * 4 * 4) as usize];
        lite.paint(&mut frame, Some(&mut grid));
        (lite, grid)
    }

    fn lines(grid: &TextGrid) -> Vec<String> {
        grid.to_text().lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
    }

    #[test]
    fn text_mode_puts_words_on_the_cell_grid() {
        let html = "<body style=\"margin:0\"><h1>Big title</h1><p style=\"font:30px serif\">Plain <b>bold</b> \
                    and <a href=\"/x\">a link</a>, done.</p><p>Second paragraph</p></body>";
        let (_, grid) = text_engine(html, 60, 12, 0.25);
        assert_eq!(lines(&grid), ["Big title", "Plain bold and a link, done.", "Second paragraph"]);
        let text = grid.to_text();
        let row = text.lines().position(|l| l.contains("Plain")).unwrap();
        let col = text.lines().nth(row).unwrap().find("bold").unwrap();
        assert!(grid.get(col, row).bold && !grid.get(0, row).bold, "bold must carry over to the terminal");
        let link = text.lines().nth(row).unwrap().find("link").unwrap();
        assert_ne!(grid.get(link, row).color, grid.get(0, row).color, "links keep their colour");
    }

    #[test]
    fn text_mode_leaves_no_glyph_pixels() {
        let html = "<body style=\"margin:0;background:#fff\"><p>Some words here</p></body>";
        let send: Send_ = Arc::new(|_| {});
        let mut lite = Lite::new(send, 1, 1, 1.0);
        lite.resize(120, 48, 0.25, Some((2, 4)));
        lite.show("https://example.test/", html);
        let mut grid = TextGrid::default();
        let mut frame = vec![0u8; 120 * 48 * 4];
        lite.paint(&mut frame, Some(&mut grid));
        assert!(grid.count > 10);
        assert!(frame.chunks_exact(4).all(|p| p[0] > 250 && p[1] > 250 && p[2] > 250), "text must not be rasterised");
    }

    #[test]
    fn text_hidden_behind_a_box_is_dropped() {
        let html = "<body style=\"margin:0\"><p style=\"margin:0\">underneath text</p>\
                    <div style=\"position:absolute;top:0;left:0;width:80px;height:40px;background:#000\"></div></body>";
        let (_, grid) = text_engine(html, 60, 8, 0.25);
        // The box covers the first 10 columns (80 CSS px at 8 px per column): "underneath".
        assert_eq!(lines(&grid), ["text"]);
    }

    #[test]
    fn text_mode_follows_zoom() {
        let html = "<body style=\"margin:0\"><p style=\"margin:0\">zoomed words stay on the grid</p></body>";
        let (mut lite, _) = text_engine(html, 60, 8, 0.25);
        lite.resize(120, 32, 0.5, Some((2, 4)));
        let mut grid = TextGrid::default();
        let mut frame = vec![0u8; 120 * 32 * 4];
        lite.paint(&mut frame, Some(&mut grid));
        assert_eq!(lines(&grid), ["zoomed words stay on the grid"]);
    }

    #[test]
    fn pixel_mode_reports_no_text() {
        let (mut lite, _) = engine();
        let mut grid = TextGrid::default();
        let mut frame = vec![0u8; 400 * 300 * 4];
        lite.paint(&mut frame, Some(&mut grid));
        assert_eq!(grid.count, 0);
    }
}
