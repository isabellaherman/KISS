//! Raw terminal control: raw mode, alternate screen, size, and guaranteed restore.

use std::io;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

const STDIN: i32 = 0;
const STDOUT: i32 = 1;

static ORIGINAL: OnceLock<libc::termios> = OnceLock::new();
static ACTIVE: AtomicBool = AtomicBool::new(false);
static KITTY_IMAGES: AtomicBool = AtomicBool::new(false);

/// Alt screen, hidden cursor, mouse (any-motion + SGR coordinates), bracketed paste.
const ENTER: &[u8] = b"\x1b[?1049h\x1b[?25l\x1b[?1003h\x1b[?1006h\x1b[?2004h\x1b[2J";
const LEAVE: &[u8] = b"\x1b[?2026l\x1b[0m\x1b[?2004l\x1b[?1006l\x1b[?1003l\x1b[?25h\x1b[?1049l";
pub const KITTY_DELETE_ALL: &[u8] = b"\x1b_Ga=d,d=A,q=2\x1b\\";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WinSize {
    pub cols: u16,
    pub rows: u16,
    /// Pixel size of the text area; 0 when the terminal does not report it.
    pub xpx: u16,
    pub ypx: u16,
}

pub fn is_tty() -> bool {
    unsafe { libc::isatty(STDIN) == 1 && libc::isatty(STDOUT) == 1 }
}

pub fn size() -> WinSize {
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    let ok = unsafe { libc::ioctl(STDOUT, libc::TIOCGWINSZ as _, &mut ws) } == 0;
    if !ok || ws.ws_col == 0 || ws.ws_row == 0 {
        return WinSize { cols: 80, rows: 24, xpx: 0, ypx: 0 };
    }
    WinSize { cols: ws.ws_col, rows: ws.ws_row, xpx: ws.ws_xpixel, ypx: ws.ws_ypixel }
}

/// Put the terminal in raw mode (no screen changes yet). Idempotent.
pub fn enter_raw() -> io::Result<()> {
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    if unsafe { libc::tcgetattr(STDIN, &mut t) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let _ = ORIGINAL.set(t);
    unsafe { libc::cfmakeraw(&mut t) };
    t.c_cc[libc::VMIN] = 1;
    t.c_cc[libc::VTIME] = 0;
    if unsafe { libc::tcsetattr(STDIN, libc::TCSANOW, &t) } != 0 {
        return Err(io::Error::last_os_error());
    }
    install_restore_hooks();
    Ok(())
}

/// Switch to the alternate screen and enable mouse/paste reporting.
pub fn enter_screen(kitty_images: bool) {
    KITTY_IMAGES.store(kitty_images, Ordering::SeqCst);
    ACTIVE.store(true, Ordering::SeqCst);
    write_all(ENTER);
}

/// Restore the terminal. Safe to call more than once and from a panic hook.
pub fn restore() {
    if ACTIVE.swap(false, Ordering::SeqCst) {
        if KITTY_IMAGES.load(Ordering::SeqCst) {
            write_all(KITTY_DELETE_ALL);
        }
        write_all(LEAVE);
    }
    if let Some(t) = ORIGINAL.get() {
        unsafe {
            // Drop mouse reports still in flight so they do not land in the shell.
            libc::tcflush(STDIN, libc::TCIFLUSH);
            libc::tcsetattr(STDIN, libc::TCSANOW, t);
        }
    }
}

pub fn write_all(mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let n = unsafe { libc::write(STDOUT, bytes.as_ptr().cast(), bytes.len()) };
        if n > 0 {
            crate::stats::count_sent(n as usize);
            bytes = &bytes[n as usize..];
        } else if n < 0 {
            let err = io::Error::last_os_error();
            match err.kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock => {
                    let mut fd = libc::pollfd { fd: STDOUT, events: libc::POLLOUT, revents: 0 };
                    unsafe { libc::poll(&mut fd, 1, 100) };
                }
                _ => return,
            }
        } else {
            return;
        }
    }
}

/// Read available input, waiting up to `timeout_ms` (-1 = forever). Returns 0 on timeout.
pub fn read_input(buf: &mut [u8], timeout_ms: i32) -> io::Result<usize> {
    let mut fd = libc::pollfd { fd: STDIN, events: libc::POLLIN, revents: 0 };
    loop {
        let r = unsafe { libc::poll(&mut fd, 1, timeout_ms) };
        if r == 0 {
            return Ok(0);
        }
        if r < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        let n = unsafe { libc::read(STDIN, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "stdin closed"));
        }
        return Ok(n as usize);
    }
}

// --- signals -----------------------------------------------------------------

static mut SIGNAL_PIPE_WRITE: i32 = -1;

extern "C" fn on_signal(sig: libc::c_int) {
    // Async-signal-safe: one byte into the self-pipe.
    let byte = sig as u8;
    unsafe {
        let fd = SIGNAL_PIPE_WRITE;
        if fd >= 0 {
            libc::write(fd, (&byte as *const u8).cast(), 1);
        }
    }
}

/// Signals delivered through [`signals`].
pub enum Signal {
    Resize,
    Terminate,
}

/// Start listening for SIGWINCH and termination signals. `handler` runs on a
/// dedicated thread (not in signal context).
pub fn signals(mut handler: impl FnMut(Signal) + Send + 'static) {
    let mut fds = [0i32; 2];
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return;
    }
    unsafe {
        // Not inherited by programs we start (the shell tab).
        for fd in fds {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
        SIGNAL_PIPE_WRITE = fds[1];
        for sig in [libc::SIGWINCH, libc::SIGTERM, libc::SIGHUP, libc::SIGINT] {
            libc::signal(sig, on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t);
        }
    }
    let read_fd = fds[0];
    std::thread::Builder::new()
        .name("kiss-signals".into())
        .spawn(move || {
            let mut byte = [0u8; 1];
            loop {
                let n = unsafe { libc::read(read_fd, byte.as_mut_ptr().cast(), 1) };
                if n == 1 {
                    if byte[0] as i32 == libc::SIGWINCH {
                        handler(Signal::Resize);
                    } else {
                        handler(Signal::Terminate);
                    }
                } else if n == 0 {
                    return;
                }
            }
        })
        .ok();
}

fn install_restore_hooks() {
    static ONCE: AtomicBool = AtomicBool::new(false);
    if ONCE.swap(true, Ordering::SeqCst) {
        return;
    }
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        default_hook(info);
    }));
}
