//! Web engines. The light engine (Blitz) runs in-process; the full engine
//! (Servo) runs as a separate helper process behind the same interface.

pub mod lite;
pub mod net;
pub mod remote;
pub mod text;

pub use kiss_proto::Pointer;

use crate::term::input::{Key, Mods};

/// Messages an engine sends back to the app from its worker threads.
pub enum EngineMsg {
    /// Something changed (a resource loaded, a redraw was requested): repaint.
    Wake,
    /// A top-level page finished loading (or failed). `seq` identifies the navigation.
    Page { seq: u64, result: Result<net::Page, String> },
    /// The page asked to navigate (link click, form submission).
    Navigate(Box<blitz_traits::navigation::NavigationOptions>),
    /// News from the helper process of the full engine.
    Remote(kiss_proto::FromEngine),
}

/// What the app needs from an engine. Coordinates are frame pixels.
pub trait Engine {
    fn navigate(&mut self, url: url::Url);
    /// Follow a navigation requested by the page itself (may be a form POST).
    fn follow(&mut self, options: Box<blitz_traits::navigation::NavigationOptions>);
    /// Scroll to an anchor in the current page. Returns false if it does not exist.
    fn scroll_to_fragment(&mut self, fragment: &str) -> bool;
    fn handle(&mut self, msg: EngineMsg) -> Handled;
    /// `text_cell` is the frame pixels per terminal cell when the painter
    /// writes page text as characters; the engine then lays text out on that grid.
    fn resize(&mut self, width: u32, height: u32, scale: f32, text_cell: Option<(u32, u32)>);
    /// Process pending work. Call before painting.
    fn tick(&mut self);
    /// Render the current page into `rgba` (premultiplied, width*height*4 bytes).
    /// With `text`, the page's text goes there instead of into the pixels.
    fn paint(&mut self, rgba: &mut [u8], text: Option<&mut crate::paint::TextGrid>);
    fn is_animating(&self) -> bool;

    fn pointer(&mut self, kind: Pointer, x: f32, y: f32, mods: Mods);
    fn wheel(&mut self, lines_x: f64, lines_y: f64, x: f32, y: f32);
    fn key(&mut self, key: Key, mods: Mods);
    fn paste(&mut self, text: String);
    fn scroll_by(&mut self, dx: f64, dy: f64);
    fn scroll_to(&mut self, y: f64);
    fn scroll_y(&self) -> f64;
    /// Viewport height in CSS pixels.
    fn page_height(&self) -> f64;
    fn focus_next(&mut self, backwards: bool);
    fn text_input_focused(&self) -> bool;

    fn url(&self) -> &str;
    fn title(&self) -> Option<String>;
    fn loading(&self) -> bool;
    /// Target of the link under the pointer, if any.
    fn hovered_link(&self) -> Option<String>;
    /// The process doing this engine's work, when it is not kiss itself.
    fn helper_pid(&self) -> Option<u32> {
        None
    }
}

/// Outcome of [`Engine::handle`].
pub enum Handled {
    None,
    /// A new page is now showing at this URL.
    PageShown(String),
    /// The page failed to load.
    PageFailed(String),
    /// The page wants to go somewhere: the app decides (history, tabs).
    WantsNavigate(Box<blitz_traits::navigation::NavigationOptions>),
}
