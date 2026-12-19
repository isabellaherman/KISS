//! `kiss -t`: open the browser in a new tab of the same terminal session.
//!
//! There is no escape sequence for "open a tab", so a terminal emulator's own
//! tabs cannot be reached from the far side of an SSH connection. Multiplexers
//! can: they run on the same host as kiss, so the new tab keeps the host, the
//! directory and the environment.

use std::process::Command;

pub enum TabResult {
    Opened,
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
        return TabResult::Unavailable(
            "built-in tabs are not implemented yet (new tabs currently need tmux or zellij)".into(),
        );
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
