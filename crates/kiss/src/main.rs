//! KISS Terminal: a fast, lightweight web browser that renders inside your terminal.

mod app;
mod engine;
mod paint;
mod shell;
mod stats;
mod tabs;
mod term;
mod ui;
mod url_input;

use app::{Options, PainterChoice};

const HELP: &str = "\
KISS Terminal - a fast, lightweight web browser inside your terminal

USAGE
    kiss [OPTIONS] [URL | SEARCH TERMS]

OPTIONS
    -t, --tab        Open in a tab, keeping a shell in the same session
                     (same host, same directory): a tmux or zellij tab
                     inside those, otherwise kiss's own tabs (Ctrl+\\
                     switches between the shell and the page)
        --full       Use the full engine: Servo, with JavaScript. Slower
                     to start and far heavier than the default light
                     engine; needs the kiss-engine-servo helper.
                     Alt+J switches engines while browsing
        --blocks     Draw with block characters (works in every terminal)
        --kitty      Draw real pixels with the kitty graphics protocol
        --sixel      Draw real pixels with sixel images
        --iterm      Draw real pixels with iTerm2 inline images (iTerm2
                     asks for confirmation before showing each one)
        --zoom N     Page zoom factor (default 1.0)
        --fps N      Maximum frames per second (default 30)
        --splash     Play the opening animation and exit (it also plays
                     when kiss is started without an address)
        --selftest   Load the URL without a terminal and print timings
                     (add --png FILE to save what was rendered, or
                     --dump to print the page as block mode shows it)
    -h, --help       Show this help
    -V, --version    Show the version

KEYS
    Ctrl+L address   Ctrl+R reload   Alt+Left/Right history
    Alt+plus/minus zoom   Tab next link   Alt+J JavaScript on/off
    Ctrl+Q quit
";

fn main() {
    let mut opts = Options { url: None, painter: PainterChoice::Auto, fps: 30, zoom: 1.0, tabs: false, full: false };
    let mut tab = false;
    let mut selftest = false;
    let mut dump = false;
    let mut png: Option<String> = None;
    let mut words: Vec<String> = Vec::new();
    let mut forwarded: Vec<String> = Vec::new();
    let mut args = std::env::args().skip(1);
    let fail = |msg: String| -> ! {
        eprintln!("kiss: {msg}\nTry 'kiss --help'.");
        std::process::exit(2);
    };
    while let Some(arg) = args.next() {
        let mut number = |name: &str| -> f32 {
            let value = args.next().unwrap_or_else(|| fail(format!("{name} needs a value")));
            forwarded.push(name.to_string());
            forwarded.push(value.clone());
            value.parse().ok().filter(|n: &f32| *n > 0.0).unwrap_or_else(|| fail(format!("{name}: '{value}' is not a positive number")))
        };
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{HELP}");
                return;
            }
            "-V" | "--version" => {
                println!("kiss {}", env!("CARGO_PKG_VERSION"));
                return;
            }
            "-t" | "--tab" => tab = true,
            "--blocks" | "--kitty" | "--sixel" | "--iterm" => {
                opts.painter = match arg.as_str() {
                    "--blocks" => PainterChoice::Blocks,
                    "--kitty" => PainterChoice::Kitty,
                    "--sixel" => PainterChoice::Sixel,
                    _ => PainterChoice::Iterm,
                };
                forwarded.push(arg);
            }
            "--full" => {
                opts.full = true;
                forwarded.push(arg);
            }
            "--splash" => {
                if ui::splash::play() == ui::splash::Played::No {
                    eprintln!("kiss: the animation needs a terminal at least 52 columns wide.");
                    std::process::exit(1);
                }
                return;
            }
            "--selftest" => selftest = true,
            "--dump" => (selftest, dump) = (true, true),
            "--png" => png = Some(args.next().unwrap_or_else(|| fail("--png needs a file name".into()))),
            "--zoom" => opts.zoom = number("--zoom"),
            "--fps" => opts.fps = number("--fps") as u32,
            "--" => words.extend(args.by_ref()),
            flag if flag.starts_with('-') && flag.len() > 1 => fail(format!("unknown option '{flag}'")),
            _ => words.push(arg),
        }
    }
    if !words.is_empty() {
        opts.url = Some(words.join(" "));
    }

    if selftest {
        let target = opts.url.unwrap_or_else(|| fail("--selftest needs a URL".into()));
        match app::selftest(&target, 1280, 800, png.as_deref(), dump.then_some((100, 40)), opts.full) {
            Ok(()) => return,
            Err(error) => {
                eprintln!("kiss: selftest failed: {error}");
                std::process::exit(1);
            }
        }
    }

    // Inside the shell tab of another kiss: that one shows the page.
    if tabs::send_to_owner(opts.url.as_deref().unwrap_or("")) {
        return;
    }

    if tab {
        forwarded.extend(opts.url.clone());
        match tabs::open_in_tab(&forwarded) {
            tabs::TabResult::Opened => return,
            tabs::TabResult::BuiltIn => opts.tabs = true,
            tabs::TabResult::Unavailable(reason) => {
                eprintln!("kiss: {reason}; opening here instead.");
            }
        }
    }

    // Started without an address: the opening animation, then the start page.
    if opts.url.is_none() && ui::splash::play() == ui::splash::Played::Interrupted {
        std::process::exit(130);
    }

    if let Err(error) = app::run(opts) {
        term::tty::restore();
        eprintln!("kiss: {error}");
        std::process::exit(1);
    }
}
