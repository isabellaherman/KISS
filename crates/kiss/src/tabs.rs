//! `kiss -t`: open the browser in a new tab of the same terminal session.
//!
//! There is no escape sequence for "open a tab", so a terminal emulator's own
//! tabs cannot be reached from the far side of an SSH connection. Multiplexers
//! can: they run on the same host as kiss, so the new tab keeps the host, the
//! directory and the environment. Without one, kiss provides the tabs itself
//! (see `shell.rs`), and a `kiss` started inside its shell tab hands the URL
//! to the kiss that owns the terminal through a socket.

use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::Command;

/// Environment variable naming the socket of the kiss that owns the terminal.
pub const SOCKET_ENV: &str = "KISS_SOCKET";

/// Listen for URLs sent by `kiss` commands run inside our shell tab. Returns
/// the socket path to pass down in [`SOCKET_ENV`].
pub fn listen(mut open: impl FnMut(String) + Send + 'static) -> Option<PathBuf> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").filter(|d| !d.is_empty()).map(PathBuf::from);
    let path = dir.unwrap_or_else(std::env::temp_dir).join(format!("kiss-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&path);
    // Only this user may connect.
    let old_mask = unsafe { libc::umask(0o177) };
    let listener = UnixListener::bind(&path);
    unsafe { libc::umask(old_mask) };
    let listener = listener.ok()?;
    std::thread::Builder::new()
        .name("kiss-socket".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut text = String::new();
                if stream.take(8192).read_to_string(&mut text).is_ok() {
                    open(text.trim().to_string());
                }
            }
        })
        .ok()?;
    Some(path)
}

/// If we are running inside a kiss shell tab, ask that kiss to open `url`
/// (empty: just show its browser tab). Returns true if it took the request.
pub fn send_to_owner(url: &str) -> bool {
    let Some(path) = std::env::var_os(SOCKET_ENV).filter(|p| !p.is_empty()) else { return false };
    match UnixStream::connect(path) {
        Ok(mut stream) => stream.write_all(url.as_bytes()).is_ok(),
        Err(_) => false, // a stale variable: that kiss is gone
    }
}

pub enum TabResult {
    /// A multiplexer opened the tab: nothing left to do here.
    Opened,
    /// No multiplexer: kiss provides the tabs itself.
    BuiltIn,
    Unavailable(String),
}

fn run(program: &str, args: &[String]) -> Result<(), String> {
    match Command::new(program).args(args).status() {
        Ok(status) if status.success() => Ok(()),
        Ok(status) => Err(format!("{program} exited with {status}")),
        Err(e) => Err(format!("could not run {program}: {e}")),
    }
}

/// The command line a multiplexer should run in the new tab.
pub fn tab_command(multiplexer: &str, exe: &str, cwd: &str, kiss_args: &[String]) -> Vec<String> {
    let mut cmd: Vec<String> = match multiplexer {
        "zellij" => ["action", "new-tab", "--name", "kiss", "--cwd", cwd, "--close-on-exit", "--"]
            .iter()
            .map(|s| s.to_string())
            .collect(),
        _ => ["new-window", "-n", "kiss", "-c", cwd, "--"].iter().map(|s| s.to_string()).collect(),
    };
    cmd.push(exe.to_string());
    cmd.extend(kiss_args.iter().cloned());
    cmd
}

pub fn open_in_tab(kiss_args: &[String]) -> TabResult {
    let exe = match std::env::current_exe() {
        Ok(path) => path.to_string_lossy().into_owned(),
        Err(e) => return TabResult::Unavailable(format!("cannot find the kiss executable ({e})")),
    };
    let cwd = std::env::current_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| ".".into());
    let inside = |var: &str| std::env::var_os(var).is_some_and(|v| !v.is_empty());

    let multiplexer = if inside("ZELLIJ") {
        "zellij"
    } else if inside("TMUX") {
        "tmux"
    } else {
        return TabResult::BuiltIn;
    };
    match run(multiplexer, &tab_command(multiplexer, &exe, &cwd, kiss_args)) {
        Ok(()) => TabResult::Opened,
        Err(e) => TabResult::Unavailable(e),
    }
}

#[cfg(test)]
mod tests {
    use super::tab_command;

    #[test]
    fn socket_delivers_urls_to_the_owner() {
        let (tx, rx) = std::sync::mpsc::channel();
        let path = super::listen(move |url| tx.send(url).unwrap()).expect("listen");
        let mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).unwrap().permissions());
        assert_eq!(mode & 0o077, 0, "socket must be private to the user");
        let mut stream = std::os::unix::net::UnixStream::connect(&path).unwrap();
        std::io::Write::write_all(&mut stream, b"example.com/a b\n").unwrap();
        drop(stream);
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap(), "example.com/a b");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn zellij_command_keeps_directory_and_arguments() {
        let cmd = tab_command("zellij", "/usr/bin/kiss", "/srv/app", &["--blocks".into(), "localhost:3000".into()]);
        assert_eq!(
            cmd,
            ["action", "new-tab", "--name", "kiss", "--cwd", "/srv/app", "--close-on-exit", "--", "/usr/bin/kiss", "--blocks", "localhost:3000"]
        );
    }

    #[test]
    fn tmux_command_keeps_directory_and_arguments() {
        let cmd = tab_command("tmux", "/usr/bin/kiss", "/srv/app", &["example.com".into()]);
        assert_eq!(cmd, ["new-window", "-n", "kiss", "-c", "/srv/app", "--", "/usr/bin/kiss", "example.com"]);
    }
}
