# KISS Terminal

A fast, lightweight web browser that renders inside your terminal.
No Chromium, no Node, one small binary. *Keep it super simple.*

## Install

**Debian, Ubuntu and relatives**, for every user of the machine:

```sh
curl -fsSLO https://github.com/isabellaherman/KISS/releases/latest/download/kiss_$(dpkg --print-architecture).deb
sudo apt install ./kiss_$(dpkg --print-architecture).deb
```

The package is one file, `/usr/bin/kiss`. To update, run the same two lines
again. To remove it:

```sh
sudo apt remove kiss
```

**Any other Linux, and macOS**, for your user only:

```sh
curl -fsSL https://isabellaherman.github.io/KISS/install.sh | sh
```

This puts `kiss` in `~/.local/bin` (add that directory to your `PATH` if the
script says it is not there). To remove it:

```sh
rm -f ~/.local/bin/kiss ~/.local/bin/kiss-engine-servo
```

`kiss` keeps no configuration, cache or history on disk, so there is nothing
else to clean up either way. (The optional full engine writes two small font
files to the temporary directory while it runs.)

Linux (x86_64 and aarch64, glibc 2.17+ or musl) and macOS. The binary has no
runtime dependencies: TLS root certificates and a fallback font are built in,
so it works on a bare server over SSH.

## Use

```sh
kiss                         # the opening animation, then a page to type an address in
kiss example.com             # takes over the terminal
kiss localhost:3000          # your dev server (also on the far side of SSH)
kiss rust terminal browser   # anything that is not an address is a search
kiss -t example.com          # open in a tab, keeping a shell in the same session
kiss --full app.example.com  # with JavaScript (the optional full engine, see below)
```

| Key | Action |
| --- | --- |
| `Ctrl+L` | edit the address |
| `Ctrl+R` | reload |
| `Alt+←` / `Alt+→` | back / forward |
| `Alt+plus` / `Alt+minus` / `Alt+0` | zoom in / out / reset |
| `Tab` / `Shift+Tab` | next / previous link or field |
| `Alt+J` | JavaScript on / off: reload the page in the other engine |
| arrows, `PgUp` / `PgDn`, `Space`, wheel | scroll |
| `Ctrl+Q` | quit (with `-t`: close the browser tab) |
| `Ctrl+\` | with `-t`: switch between the shell tab and the browser tab |

Options: `--blocks`, `--kitty`, `--sixel`, `--iterm` force a drawing method
(the default is detected), `--full`, `--zoom N`, `--fps N`. `kiss --splash` plays the
opening animation and exits. `kiss --selftest URL` loads a page without
a terminal and prints timings; `kiss --dump URL` also prints the first screen
as text, the way block mode shows it.

The bottom line shows what kiss is costing: data sent to the terminal (total
and per second, which is what a slow SSH link feels), memory, processor and
the time the last frame took. With `--full`, memory and processor include the
engine's process. The numbers are refreshed once a second while something is
happening and not at all when the page is still.

## How it draws

kiss picks the best method the terminal can show without asking you anything:

- **Real pixels** where the terminal supports the kitty graphics protocol
  (kitty, Ghostty, newer iTerm2). The page is split into tiles and only tiles
  that changed are sent, zlib-compressed.
- **Sixel images** where the terminal has those instead (older iTerm2,
  WezTerm, Konsole, Windows Terminal, foot, xterm). Also real pixels, tile by
  tile, but at most 256 colours per tile, so photographs lose some, and more
  data on the wire.
- **Colour blocks and real text** everywhere else (GNOME Terminal, Alacritty,
  Terminal.app, ...): boxes and images are drawn as quadrant glyphs, 2x4
  pixels per cell, and the page's text is written as ordinary terminal
  characters, so it is as sharp as the rest of your terminal. To make that
  possible, pages are laid out with one monospace font at one size in this
  mode. Only cells that changed are rewritten.

iTerm2's own inline images are only used when asked for with `--iterm`:
iTerm2 puts up an "Allow Terminal-Initiated Display?" question for every image
a program sends that way, and kiss sends one per changed tile.

Every frame is wrapped in a synchronized update, written with a single
`write`, and nothing is drawn while the page is idle.

## Engine

The default engine is [Blitz](https://github.com/DioxusLabs/blitz): Stylo
(Firefox's CSS engine), Taffy layout, Parley text and the `vello_cpu`
rasteriser. It runs in-process, entirely on the CPU, with no GPU, X11 or
Wayland.

**It does not run JavaScript.** It is good for documentation, articles,
search results, wikis and server-rendered apps. Sites that are built in the
browser by scripts, or that sit behind a JavaScript challenge, will not work.

Measured on an Apple M-series laptop (`kiss --selftest`):

| | |
| --- | --- |
| Binary | 18 MB (macOS arm64), 19-21 MB (Linux) |
| Engine start | 30-50 ms |
| Repaint, 1280x800 | 0.3-6 ms |
| Memory | 36 MB (simple page) to about 100 MB (long Wikipedia article) |

## Full engine: `kiss --full`

For pages that need JavaScript there is a second engine,
[Servo](https://servo.org) (SpiderMonkey for scripts; still no Chromium). It
is a separate program, `kiss-engine-servo`, that `kiss` starts only when asked:
with `--full`, or with `Alt+J` on the page you are looking at. `kiss` itself
stays as small and as quick as it is without it.

```sh
curl -fsSL https://isabellaherman.github.io/KISS/install.sh | sh -s -- --full
```

It is not light, and it is not "any distro":

| | |
| --- | --- |
| Download | about 40 MB (98 MB on disk) |
| First frame | about 0.4 s for a simple page, against 0.3 s with the light engine |
| Memory | 90-120 MB (Hacker News), 150-180 MB (a Wikipedia article), more while scrolling |
| Idle | no CPU on a page that is not animating |
| Linux needs | glibc 2.35+ (Ubuntu 22.04, Debian 12 or newer), fontconfig, and Mesa for software OpenGL: `libfontconfig1 libegl1 libgl1-mesa-dri` on Debian/Ubuntu. No GPU or display is used |
| Builds | Linux x86_64 and aarch64, macOS on Apple silicon |

(Measured on an Apple M-series laptop.) Servo is younger than the big
engines: many sites work, some do not, and sites behind a bot check may turn
it away.

In block mode the page's text is written as terminal characters here too.
Servo cannot say where each word is, so `kiss` lays the page out with a font
whose every glyph is one blank cell and asks the page where its text ended
up. Text drawn by generated content (`::before`, counters) is not seen, a
page that watches its own elements will notice being measured, and a page
gets pixel text instead if that font cannot be used.

`KISS_ENGINE_SERVO=/path/to/kiss-engine-servo` points `kiss` at a helper
elsewhere; `KISS_ENGINE_LOG=FILE` saves what the helper prints.

## `kiss -t`: tabs in the same session

A new tab in your terminal emulator starts a new local shell: it drops the SSH
session and the directory you were in. Terminal emulators have no escape
sequence for "open a tab", so their tabs cannot be reached from the far side
of an SSH connection at all. `kiss -t` keeps everything on the host where
`kiss` runs instead:

- **Inside tmux or zellij** it opens a new tab of the multiplexer, in the
  same directory.
- **Everywhere else** `kiss` provides the tabs itself. The last row of the
  terminal becomes a tab bar with two tabs: a shell (your `$SHELL`, started in
  the same directory with the same environment, so still inside the SSH
  session) and the browser. `Ctrl+\` switches between them.

In the shell tab, `kiss URL` opens the page in the browser tab and switches to
it. `Ctrl+Q` closes the browser tab while the shell tab is in use; `exit` in
the shell closes the shell tab. When both are closed you are back in the shell
you started from.

The shell tab is a new shell, not the one you typed `kiss -t` in (that one is
waiting for `kiss` to finish), and it has no scrollback: pipe long output
through a pager.

## Roadmap

1. Scrollback in the shell tab.
2. Sixel output.

## Build

```sh
cargo build --release          # needs the Rust version in rust-toolchain.toml
cargo test
```

Portable Linux binaries are cross-compiled with
[cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild); see
`.github/workflows/build.yml`.

The full engine is a project of its own, so that building `kiss` never
builds Servo (several hundred crates, many minutes):

```sh
cd engines/servo && cargo build --release
KISS_ENGINE_SERVO=engines/servo/target/release/kiss-engine-servo target/release/kiss --full example.com
```

On Linux it needs the packages listed in the `engine` job of the workflow.

## Layout

```
crates/kiss/src/
  term/     raw mode, input parser, capability detection
  paint/    block, kitty and iTerm2 painters
  engine/   engine interface, Blitz engine, networking
  ui/       address bar, status line, tab bar, opening animation
  app.rs    event loop, history, tabs, frame pacing
  shell.rs  the shell tab: a shell on a pty
  tabs.rs   kiss -t: multiplexer tabs and the socket to the owning kiss
crates/kiss-proto/   messages between kiss and the full engine
engines/servo/       kiss-engine-servo: Servo behind that protocol
tools/      pty harness used to test the real binary; the cell font generator;
            the Debian package builder
site/       GitHub Pages: landing page and install.sh
spikes/     throwaway experiments that validated the design
```

## Credits

Built on Blitz, Stylo, Taffy, Parley, vello and rustls; the full engine is
Servo. The bundled fallback
font is DejaVu (Bitstream Vera licence). The terminal rendering approach
follows [Carbonyl](https://github.com/fathyb/carbonyl).
