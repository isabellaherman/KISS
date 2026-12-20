//! The full engine: Servo, with JavaScript, in a helper process.
//!
//! `kiss` never links Servo. It starts `kiss-engine-servo`, hands it one end
//! of a socket pair as standard input, and speaks `kiss-proto` over it. The
//! helper pushes a frame whenever the page changes and waits for our
//! acknowledgement before sending the next, so it renders no faster than the
//! terminal draws.

use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

use kiss_proto::{FromEngine, TextRun, ToEngine, VERSION};
use unicode_width::UnicodeWidthChar;

use super::{Engine, EngineMsg, Handled, Pointer};
use crate::paint::{TextCell, TextGrid};
use crate::term::input::{Key, Mods};

/// File name of the helper program.
pub const HELPER: &str = "kiss-engine-servo";
/// Environment variable that overrides where the helper is looked for.
pub const HELPER_ENV: &str = "KISS_ENGINE_SERVO";
/// Environment variable naming a file for the helper's own log output.
const LOG_ENV: &str = "KISS_ENGINE_LOG";

type Send_ = Arc<dyn Fn(EngineMsg) + Send + Sync>;

/// Where the helper is: `$KISS_ENGINE_SERVO`, next to this program, in
/// `../lib/kiss/` from it, or on `$PATH`.
pub fn find_helper() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os(HELPER_ENV).filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(path)).filter(|p| p.is_file());
    }
    let mut places = Vec::new();
    if let Ok(exe) = std::env::current_exe().and_then(|exe| exe.canonicalize()) {
        if let Some(dir) = exe.parent() {
            places.push(dir.join(HELPER));
            places.push(dir.join("../lib/kiss").join(HELPER));
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        places.extend(std::env::split_paths(&path).map(|dir| dir.join(HELPER)));
    }
    places.into_iter().find(|p| p.is_file())
}

pub struct Remote {
    child: Child,
    socket: UnixStream,
    size: (u32, u32),
    scale: f32,
    text_cell: Option<(u32, u32)>,
    /// The latest picture of the page, and its text when we write that ourselves.
    frame: Option<(u32, u32, Vec<u8>)>,
    runs: Vec<TextRun>,
    /// The helper is waiting to hear that we drew `frame`.
    unacknowledged: bool,
    /// We asked for a page and have not been told its final address yet.
    navigating: bool,
    url: String,
    title: Option<String>,
    status: Option<String>,
    loading: bool,
    text_input: bool,
    scroll_y: f64,
    /// Scroll position to restore once the page we asked for has loaded.
    restore_scroll: Option<f64>,
    gone: bool,
}

impl Remote {
    /// Start the helper. Events arrive through `send`, like the light engine's.
    pub fn spawn(helper: &Path, send: Send_) -> io::Result<Remote> {
        let (ours, theirs) = UnixStream::pair()?;
        let log = match std::env::var_os(LOG_ENV) {
            Some(path) => Stdio::from(std::fs::File::create(path)?),
            None => Stdio::null(),
        };
        let child = Command::new(helper)
            .stdin(Stdio::from(OwnedFd::from(theirs)))
            .stdout(Stdio::null())
            .stderr(log)
            .spawn()?;

        let mut reader = ours.try_clone()?;
        std::thread::Builder::new().name("kiss-engine".into()).spawn(move || {
            let mut started = false;
            loop {
                match FromEngine::read(&mut reader) {
                    Ok(msg) => {
                        started = true;
                        send(EngineMsg::Remote(msg));
                    }
                    Err(_) => {
                        // A helper that never spoke most likely could not be loaded.
                        let reason = if started {
                            "the full engine stopped".to_string()
                        } else {
                            format!(
                                "the full engine could not start (on Linux it needs glibc, fontconfig and Mesa's libEGL; \
                                 set {LOG_ENV}=FILE to see why)"
                            )
                        };
                        send(EngineMsg::Remote(FromEngine::Failed { reason }));
                        break;
                    }
                }
            }
        })?;

        let mut remote = Remote {
            child,
            socket: ours,
            size: (0, 0),
            scale: 1.0,
            text_cell: None,
            frame: None,
            runs: Vec::new(),
            unacknowledged: false,
            navigating: false,
            url: String::new(),
            title: None,
            status: None,
            loading: false,
            text_input: false,
            scroll_y: 0.0,
            restore_scroll: None,
            gone: false,
        };
        remote.send(ToEngine::Hello { version: VERSION });
        Ok(remote)
    }

    fn send(&mut self, msg: ToEngine) {
        if !self.gone && kiss_proto::send(&mut self.socket, &msg.encode()).is_err() {
            self.gone = true;
        }
    }

    fn on_event(&mut self, msg: FromEngine) -> Handled {
        match msg {
            FromEngine::Hello { version, .. } => {
                if version != VERSION {
                    self.gone = true;
                    return Handled::PageFailed(format!(
                        "{HELPER} speaks protocol {version} but this kiss needs {VERSION}: reinstall both"
                    ));
                }
            }
            FromEngine::Frame { width, height, rgba, text } => {
                self.frame = Some((width, height, rgba));
                self.runs = text;
                self.unacknowledged = true;
            }
            FromEngine::Url { url } => {
                // Servo follows links and redirects by itself and tells us afterwards.
                if !self.navigating && url == self.url {
                    return Handled::None;
                }
                if !self.navigating && self.url.is_empty() {
                    return Handled::None; // nothing was asked for yet
                }
                self.navigating = false;
                self.url = url.clone();
                self.title = None;
                self.scroll_y = 0.0;
                return Handled::PageShown(url);
            }
            FromEngine::Title { title } => self.title = title.filter(|t| !t.is_empty()),
            FromEngine::Status { text } => self.status = text,
            FromEngine::Loading { loading } => {
                self.loading = loading;
                if !loading {
                    if let Some(y) = self.restore_scroll.take() {
                        self.send(ToEngine::ScrollTo { y });
                    }
                }
            }
            FromEngine::Animating { .. } => {}
            FromEngine::TextInput { focused } => self.text_input = focused,
            FromEngine::Scrolled { y } => self.scroll_y = y,
            FromEngine::Failed { reason } => {
                self.loading = false;
                self.navigating = false;
                return Handled::PageFailed(reason);
            }
        }
        Handled::None
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        self.send(ToEngine::Quit);
        // The helper has nothing to save; do not wait for Servo to wind down.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Engine for Remote {
    fn navigate(&mut self, url: url::Url) {
        self.navigating = true;
        self.loading = true;
        self.status = None;
        self.restore_scroll = None;
        self.send(ToEngine::Navigate { url: url.to_string() });
    }

    fn follow(&mut self, options: Box<blitz_traits::navigation::NavigationOptions>) {
        self.navigate(options.url.clone());
    }

    fn scroll_to_fragment(&mut self, _fragment: &str) -> bool {
        false
    }

    fn handle(&mut self, msg: EngineMsg) -> Handled {
        match msg {
            EngineMsg::Remote(msg) => self.on_event(msg),
            _ => Handled::None,
        }
    }

    fn resize(&mut self, width: u32, height: u32, scale: f32, text_cell: Option<(u32, u32)>) {
        if width == 0 || height == 0 || ((width, height, scale, text_cell) == (self.size.0, self.size.1, self.scale, self.text_cell)) {
            return;
        }
        self.size = (width, height);
        self.scale = scale;
        self.text_cell = text_cell;
        self.send(ToEngine::Resize { width, height, scale, text_cell });
    }

    fn tick(&mut self) {}

    fn paint(&mut self, rgba: &mut [u8], text: Option<&mut TextGrid>) {
        let (width, height) = (self.size.0 as usize, self.size.1 as usize);
        if let Some(text) = text {
            text.reset(self.size.0, self.size.1, self.text_cell.unwrap_or((1, 1)));
            for run in &self.runs {
                let color = [run.color[0], run.color[1], run.color[2], 255];
                let mut col = run.col as usize;
                for ch in run.text.chars() {
                    let wide = ch.width().unwrap_or(1) > 1;
                    if ch != ' ' {
                        text.set(col, run.row as usize, TextCell { ch, color, bold: run.bold });
                    }
                    col += 1 + wide as usize;
                }
            }
        }
        match &self.frame {
            Some((w, h, pixels)) if (*w as usize, *h as usize) == (width, height) && pixels.len() == rgba.len() => {
                rgba.copy_from_slice(pixels);
            }
            Some((w, h, pixels)) => {
                // A frame from before the last resize: show the part that fits.
                rgba.fill(255);
                let (w, h) = (*w as usize, *h as usize);
                let row = w.min(width) * 4;
                for y in 0..h.min(height) {
                    if let (Some(to), Some(from)) = (rgba.get_mut(y * width * 4..y * width * 4 + row), pixels.get(y * w * 4..y * w * 4 + row)) {
                        to.copy_from_slice(from);
                    }
                }
            }
            None => rgba.fill(255),
        }
        if self.unacknowledged {
            self.unacknowledged = false;
            self.send(ToEngine::FrameDone);
        }
    }

    /// Frames are pushed by the helper, so there is never a reason to poll.
    fn is_animating(&self) -> bool {
        false
    }

    fn pointer(&mut self, kind: Pointer, x: f32, y: f32, mods: Mods) {
        self.send(ToEngine::Pointer { kind, x, y, mods });
    }

    fn wheel(&mut self, lines_x: f64, lines_y: f64, x: f32, y: f32) {
        self.send(ToEngine::Wheel { dx: lines_x, dy: lines_y, x, y });
    }

    fn key(&mut self, key: Key, mods: Mods) {
        self.send(ToEngine::Key { key, mods });
    }

    fn paste(&mut self, text: String) {
        self.send(ToEngine::Paste { text });
    }

    fn scroll_by(&mut self, dx: f64, dy: f64) {
        self.send(ToEngine::ScrollBy { dx, dy });
    }

    fn scroll_to(&mut self, y: f64) {
        // Asked right after a navigation: the page is not there yet.
        if self.loading {
            self.restore_scroll = Some(y);
        } else {
            self.send(ToEngine::ScrollTo { y });
        }
    }

    fn scroll_y(&self) -> f64 {
        self.scroll_y
    }

    fn page_height(&self) -> f64 {
        self.size.1 as f64 / self.scale.max(0.01) as f64
    }

    fn focus_next(&mut self, backwards: bool) {
        self.send(ToEngine::Key { key: if backwards { Key::BackTab } else { Key::Tab }, mods: Mods::NONE });
    }

    fn text_input_focused(&self) -> bool {
        self.text_input
    }

    fn url(&self) -> &str {
        &self.url
    }

    fn title(&self) -> Option<String> {
        self.title.clone()
    }

    fn loading(&self) -> bool {
        self.loading
    }

    fn hovered_link(&self) -> Option<String> {
        self.status.clone()
    }

    fn helper_pid(&self) -> Option<u32> {
        Some(self.child.id())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::mpsc;
    use std::time::Duration;

    /// A stand-in helper: a shell script that answers with canned bytes, so the
    /// socket plumbing is tested without Servo.
    fn fake_helper(name: &str, events: &[FromEngine]) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kiss-remote-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let data = dir.join("events.bin");
        let mut bytes = Vec::new();
        for event in events {
            bytes.extend(event.encode());
        }
        std::fs::write(&data, bytes).unwrap();
        let script = dir.join("helper.sh");
        // Answer on the socket (fd 0), then stay until kiss hangs up.
        let mut file = std::fs::File::create(&script).unwrap();
        writeln!(file, "#!/bin/sh\ncat '{}' >&0\nexec cat >/dev/null", data.display()).unwrap();
        drop(file);
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    fn start(name: &str, events: &[FromEngine]) -> (Remote, mpsc::Receiver<EngineMsg>) {
        let (tx, rx) = mpsc::channel();
        let send: Send_ = Arc::new(move |msg| {
            let _ = tx.send(msg);
        });
        (Remote::spawn(&fake_helper(name, events), send).unwrap(), rx)
    }

    fn next(remote: &mut Remote, rx: &mpsc::Receiver<EngineMsg>) -> Handled {
        remote.handle(rx.recv_timeout(Duration::from_secs(10)).expect("an event from the helper"))
    }

    #[test]
    fn a_page_arrives_from_the_helper() {
        let frame = vec![10u8, 20, 30, 255, 40, 50, 60, 255];
        let events = [
            FromEngine::Hello { version: VERSION, engine: "fake".into() },
            FromEngine::Url { url: "about:blank".into() },
            FromEngine::Loading { loading: true },
            FromEngine::Url { url: "https://example.com/".into() },
            FromEngine::Title { title: Some("Example".into()) },
            FromEngine::Frame { width: 2, height: 1, rgba: frame.clone(), text: Vec::new() },
            FromEngine::Status { text: Some("https://example.com/more".into()) },
            FromEngine::TextInput { focused: true },
            FromEngine::Scrolled { y: 120.0 },
            FromEngine::Loading { loading: false },
        ];
        let (mut remote, rx) = start("page", &events);
        remote.resize(2, 1, 0.5, None);
        assert!(matches!(next(&mut remote, &rx), Handled::None)); // hello
        assert!(matches!(next(&mut remote, &rx), Handled::None), "the helper's blank start page is not a navigation");
        remote.navigate(url::Url::parse("https://example.com").unwrap());
        assert!(remote.loading());
        next(&mut remote, &rx);
        match next(&mut remote, &rx) {
            Handled::PageShown(url) => assert_eq!(url, "https://example.com/"),
            _ => panic!("expected the page to be shown"),
        }
        for _ in 0..6 {
            assert!(matches!(next(&mut remote, &rx), Handled::None));
        }
        assert_eq!(remote.url(), "https://example.com/");
        assert_eq!(remote.title().as_deref(), Some("Example"));
        assert_eq!(remote.hovered_link().as_deref(), Some("https://example.com/more"));
        assert!(remote.text_input_focused());
        assert_eq!(remote.scroll_y(), 120.0);
        assert!(!remote.loading());
        assert_eq!(remote.page_height(), 2.0);

        let mut pixels = vec![0u8; 8];
        assert!(remote.unacknowledged);
        remote.paint(&mut pixels, None);
        assert_eq!(pixels, frame);
        assert!(!remote.unacknowledged, "painting acknowledges the frame");
    }

    #[test]
    fn a_frame_of_another_size_is_cropped_not_trusted() {
        let events = [FromEngine::Frame { width: 1, height: 2, rgba: vec![1, 2, 3, 255, 4, 5, 6, 255], text: Vec::new() }];
        let (mut remote, rx) = start("crop", &events);
        remote.resize(2, 1, 1.0, Some((2, 4)));
        next(&mut remote, &rx);
        let mut pixels = vec![0u8; 8];
        let mut text = TextGrid::default();
        remote.paint(&mut pixels, Some(&mut text));
        assert_eq!(pixels, [1, 2, 3, 255, 255, 255, 255, 255]);
        assert_eq!(text.count, 0);
    }

    #[test]
    fn page_text_lands_on_the_cell_grid() {
        let run = |col, row, text: &str| TextRun { col, row, color: [9, 8, 7], bold: row == 1, text: text.into() };
        let events = [FromEngine::Frame {
            width: 20,
            height: 8,
            rgba: vec![255; 20 * 8 * 4],
            // The second run is wide characters, the third runs off the edge and the grid.
            text: vec![run(1, 0, "hi  there"), run(0, 1, "日本x"), run(8, 1, "edge"), run(0, 7, "gone")],
        }];
        let (mut remote, rx) = start("text", &events);
        remote.resize(20, 8, 0.25, Some((2, 4)));
        next(&mut remote, &rx);
        let mut pixels = vec![0u8; 20 * 8 * 4];
        let mut text = TextGrid::default();
        remote.paint(&mut pixels, Some(&mut text));
        assert_eq!((text.cols, text.rows), (10, 2));
        assert_eq!(text.to_text(), " hi  there\n日 本 x   ed\n".replace("日 本 x", "日\0本\0x").replace('\0', " "));
        assert_eq!(text.get(1, 0).color, [9, 8, 7, 255]);
        assert!(!text.get(1, 0).bold && text.get(0, 1).bold);
        assert_eq!(text.get(3, 0).ch, '\0', "spaces leave the cell to the picture");
    }

    #[test]
    fn a_helper_that_dies_or_is_too_old_is_reported() {
        let (mut remote, rx) = start("mute", &[]);
        // Kill it: the reader sees the socket close. It never said a word,
        // as when its libraries are missing.
        let _ = remote.child.kill();
        match next(&mut remote, &rx) {
            Handled::PageFailed(reason) => assert!(reason.contains("could not start"), "{reason}"),
            _ => panic!("expected a failure"),
        }

        let (mut remote, rx) = start("dies", &[FromEngine::Hello { version: VERSION, engine: "fake".into() }]);
        assert!(matches!(next(&mut remote, &rx), Handled::None));
        let _ = remote.child.kill();
        match next(&mut remote, &rx) {
            Handled::PageFailed(reason) => assert!(reason.contains("stopped"), "{reason}"),
            _ => panic!("expected a failure"),
        }

        let (mut remote, rx) = start("old", &[FromEngine::Hello { version: VERSION + 1, engine: "fake".into() }]);
        match next(&mut remote, &rx) {
            Handled::PageFailed(reason) => assert!(reason.contains("protocol"), "{reason}"),
            _ => panic!("expected a version failure"),
        }
    }

    #[test]
    fn a_missing_helper_is_an_error() {
        let send: Send_ = Arc::new(|_| {});
        assert!(Remote::spawn(Path::new("/nonexistent/kiss-engine-servo"), send).is_err());
    }
}
