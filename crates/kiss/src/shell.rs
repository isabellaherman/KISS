//! The shell tab of `kiss -t`: your shell on a pseudo-terminal.
//!
//! The shell runs on the same host, in the same directory and with the same
//! environment as kiss itself, so over SSH it stays inside the SSH session.
//! Its output is interpreted by a terminal emulator (the `vt100` crate) so
//! the screen can be put away and brought back when tabs are switched.

use std::fs::File;
use std::io::{self, Read};
use std::num::NonZeroU16;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Sequences that undo whatever input modes a program in the shell turned on
/// (application keys, mouse reporting, bracketed paste, cursor shape).
pub const RESET_INPUT_MODES: &[u8] =
    b"\x1b[?1l\x1b>\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1015l\x1b[?2004l\x1b[0 q";

enum FromShell {
    Output(Vec<u8>),
    Exited,
}

/// Answers the questions programs ask their terminal. Without them some
/// shells and editors wait for a reply that never comes.
#[derive(Default)]
struct Replies {
    out: Vec<u8>,
}

impl vt100::Callbacks for Replies {
    fn unhandled_csi(&mut self, screen: &mut vt100::Screen, i1: Option<u8>, _i2: Option<u8>, params: &[&[u16]], c: char) {
        let first = params.first().and_then(|p| p.first()).copied().unwrap_or(0);
        match (i1, c, first) {
            // Cursor position report.
            (None, 'n', 6) => {
                let (row, col) = screen.cursor_position();
                self.out.extend_from_slice(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes());
            }
            // Device status: OK.
            (None, 'n', 5) => self.out.extend_from_slice(b"\x1b[0n"),
            // Primary device attributes: a VT220 with ANSI colour.
            (None, 'c', 0) => self.out.extend_from_slice(b"\x1b[?62;22c"),
            // Secondary device attributes.
            (Some(b'>'), 'c', 0) => self.out.extend_from_slice(b"\x1b[>1;10;0c"),
            _ => {}
        }
    }
}

pub struct Shell {
    master: OwnedFd,
    pid: libc::pid_t,
    parser: vt100::Parser<Replies>,
    /// What the real terminal currently shows of this shell, if anything.
    shown: Option<vt100::Screen>,
    rx: Receiver<FromShell>,
    alive: bool,
}

fn nonzero(n: u16) -> NonZeroU16 {
    NonZeroU16::new(n.max(1)).unwrap()
}

fn cloexec(fd: i32) {
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags >= 0 {
            libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC);
        }
    }
}

impl Shell {
    /// Start `$SHELL` in the current directory on a new pseudo-terminal.
    /// `wake` is called from another thread whenever there is something to [`pump`](Self::pump).
    pub fn spawn(rows: u16, cols: u16, env: &[(String, String)], wake: Arc<dyn Fn() + Send + Sync>) -> io::Result<Self> {
        let mut size = libc::winsize { ws_row: rows.max(1), ws_col: cols.max(1), ws_xpixel: 0, ws_ypixel: 0 };
        let (mut master, mut slave) = (-1, -1);
        let opened = unsafe {
            libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), &mut size as *mut _ as _)
        };
        if opened != 0 {
            return Err(io::Error::last_os_error());
        }
        cloexec(master);
        cloexec(slave);
        let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };

        let program = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into());
        let mut command = Command::new(&program);
        command
            .stdin(Stdio::from(slave.try_clone()?))
            .stdout(Stdio::from(slave.try_clone()?))
            .stderr(Stdio::from(slave))
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .env("TERM_PROGRAM", "kiss")
            .env_remove("TERM_PROGRAM_VERSION")
            .env_remove("LC_TERMINAL")
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        unsafe {
            // Runs in the child: make the pty its controlling terminal.
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = command.spawn().map_err(|e| io::Error::new(e.kind(), format!("{program}: {e}")))?;
        drop(command); // closes our copies of the slave side
        let pid = child.id() as libc::pid_t;

        // Output is handed over in a small bounded queue: when the screen
        // cannot keep up, the shell is slowed down instead of memory growing.
        let (tx, rx) = mpsc::sync_channel::<FromShell>(8);
        let mut reader = File::from(master.try_clone()?);
        let (reader_tx, reader_wake) = (tx.clone(), wake.clone());
        std::thread::Builder::new().name("kiss-shell-out".into()).spawn(move || {
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        if reader_tx.send(FromShell::Output(buf[..n].to_vec())).is_err() {
                            break;
                        }
                        reader_wake();
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => break, // EIO: the last process on the pty went away
                }
            }
        })?;
        std::thread::Builder::new().name("kiss-shell-wait".into()).spawn(move || {
            let _ = child.wait();
            let _ = tx.send(FromShell::Exited);
            wake();
        })?;

        Ok(Self {
            master,
            pid,
            parser: vt100::Parser::new_with_callbacks(nonzero(rows), nonzero(cols), 0, Replies::default()),
            shown: None,
            rx,
            alive: true,
        })
    }

    pub fn alive(&self) -> bool {
        self.alive
    }

    /// Take in whatever the shell has written. Returns true if the screen may have changed.
    pub fn pump(&mut self) -> bool {
        let mut changed = false;
        // A bounded amount per call, so a flood cannot starve the rest of the app.
        for _ in 0..32 {
            match self.rx.try_recv() {
                Ok(FromShell::Output(bytes)) => {
                    self.parser.process(&bytes);
                    changed = true;
                }
                Ok(FromShell::Exited) | Err(TryRecvError::Disconnected) => {
                    self.alive = false;
                    return true;
                }
                Err(TryRecvError::Empty) => break,
            }
        }
        let replies = std::mem::take(&mut self.parser.callbacks_mut().out);
        if !replies.is_empty() {
            self.write(&replies);
        }
        changed
    }

    /// Send keyboard input (already encoded by the real terminal) to the shell.
    pub fn write(&mut self, mut bytes: &[u8]) {
        let fd = self.master.as_raw_fd();
        while !bytes.is_empty() {
            // Never block for long: if the program is not reading, drop the input.
            let mut poll = libc::pollfd { fd, events: libc::POLLOUT, revents: 0 };
            if unsafe { libc::poll(&mut poll, 1, 500) } <= 0 {
                return;
            }
            let n = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
            if n > 0 {
                bytes = &bytes[n as usize..];
            } else if n < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                return;
            }
        }
    }

    pub fn resize(&mut self, rows: u16, cols: u16) {
        let size = libc::winsize { ws_row: rows.max(1), ws_col: cols.max(1), ws_xpixel: 0, ws_ypixel: 0 };
        unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ as _, &size) };
        self.parser.set_size(nonzero(rows), nonzero(cols));
        self.shown = None;
    }

    /// The real terminal no longer shows this shell: the next render is a full one.
    pub fn forget(&mut self) {
        self.shown = None;
    }

    /// Append the escape sequences that make the real terminal show the shell's
    /// screen, cursor and input modes. Assumes rows `0..rows` belong to the shell.
    pub fn render(&mut self, out: &mut Vec<u8>) {
        let screen = self.parser.screen();
        match &self.shown {
            Some(shown) => out.extend_from_slice(screen.state_diff(shown).as_bytes()),
            None => {
                out.extend_from_slice(screen.state_formatted().as_bytes());
                out.extend_from_slice(screen.cursor_state_formatted().as_bytes());
            }
        }
        self.shown = Some(screen.clone());
    }

    #[cfg(test)]
    pub fn contents(&self) -> String {
        self.parser.screen().contents()
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        // Closing the pty hangs up everything still attached to it; the
        // signal makes sure the shell itself goes even if it ignores that.
        if self.alive {
            unsafe { libc::kill(self.pid, libc::SIGHUP) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn wait_for(shell: &mut Shell, rx: &Receiver<()>, done: impl Fn(&Shell) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(shell) {
            assert!(Instant::now() < deadline, "timed out; screen:\n{}", shell.contents());
            let _ = rx.recv_timeout(Duration::from_millis(100));
            shell.pump();
        }
    }

    fn sh() -> (Shell, Receiver<()>) {
        // SAFETY: tests in this module only read SHELL through `Shell::spawn`.
        // KISS_TEST_SHELL picks another shell (CI's /bin/sh is dash; try it locally with /bin/dash).
        let program = std::env::var("KISS_TEST_SHELL").unwrap_or_else(|_| "/bin/sh".into());
        unsafe { std::env::set_var("SHELL", program) };
        let (tx, rx) = mpsc::channel();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = tx.send(());
        });
        let env = [("KISS_TEST_VALUE".to_string(), "from-kiss".to_string()), ("PS1".to_string(), "$ ".to_string())];
        let mut shell = Shell::spawn(10, 60, &env, wake).expect("spawn /bin/sh");
        // Wait for the prompt, so that what we type is not echoed ahead of it.
        wait_for(&mut shell, &rx, |s| s.contents().contains("$ "));
        (shell, rx)
    }

    #[test]
    fn runs_commands_in_the_same_directory_with_our_environment() {
        let (mut shell, rx) = sh();
        shell.write(b"echo dir=$(pwd) val=$KISS_TEST_VALUE tty=$(tty >/dev/null && echo yes)\n");
        let cwd = std::env::current_dir().unwrap();
        let expected = format!("dir={} val=from-kiss tty=yes", cwd.display());
        // The line may wrap at 60 columns: compare without line breaks.
        wait_for(&mut shell, &rx, |s| s.contents().replace('\n', "").contains(&expected));
    }

    #[test]
    fn reports_the_window_size_and_follows_resizes() {
        let (mut shell, rx) = sh();
        shell.write(b"stty size\n");
        wait_for(&mut shell, &rx, |s| s.contents().contains("10 60"));
        shell.resize(20, 100);
        shell.write(b"stty size\n");
        wait_for(&mut shell, &rx, |s| s.contents().contains("20 100"));
    }

    #[test]
    fn answers_cursor_position_queries() {
        let (mut shell, rx) = sh();
        // Ask the terminal where the cursor is and dump the raw reply.
        shell.write(b"stty -echo -icanon min 6 time 0; printf '\\033[6n'; dd bs=6 count=1 2>/dev/null | od -An -c\n");
        wait_for(&mut shell, &rx, |s| s.contents().lines().any(|l| l.contains("033   [") && l.contains('R')));
    }

    #[test]
    fn notices_when_the_shell_exits() {
        let (mut shell, rx) = sh();
        shell.write(b"exit\n");
        wait_for(&mut shell, &rx, |s| !s.alive());
    }

    #[test]
    fn render_reproduces_the_screen_and_diffs_are_small() {
        let (mut shell, rx) = sh();
        shell.write(b"printf '\\033[31mred\\033[0m plain\\n'\n");
        wait_for(&mut shell, &rx, |s| s.contents().contains("red plain"));
        let mut full = Vec::new();
        shell.render(&mut full);
        let mut real = vt100::Parser::new(nonzero(10), nonzero(60), 0);
        real.process(&full);
        assert_eq!(real.screen().contents(), shell.contents());
        let shown = real.screen().contents();
        let (row, line) = shown.lines().enumerate().find(|(_, l)| l.contains("red plain")).unwrap();
        let col = line.find("red plain").unwrap();
        assert_eq!(real.screen().cell(row as u16, col as u16).unwrap().fgcolor(), vt100::Color::Idx(1));
        assert_eq!(real.screen().cell(row as u16, col as u16 + 4).unwrap().fgcolor(), vt100::Color::Default);
        assert_eq!(real.screen().cursor_position(), shell.parser.screen().cursor_position());

        // Nothing changed: nothing to write.
        let mut again = Vec::new();
        shell.render(&mut again);
        assert!(again.is_empty(), "unchanged screen wrote {again:?}");

        // A small change is a small update that lands on the same screen.
        shell.write(b"echo more\n");
        wait_for(&mut shell, &rx, |s| s.contents().lines().any(|l| l.ends_with("more") && !l.contains("echo")));
        let mut diff = Vec::new();
        shell.render(&mut diff);
        assert!(!diff.is_empty() && diff.len() < full.len());
        real.process(&diff);
        assert_eq!(real.screen().contents(), shell.contents());
    }
}
