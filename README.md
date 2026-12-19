# KISS Terminal

A fast, lightweight web browser that renders inside your terminal.
No Chromium, no Node, one small binary. *Keep it super simple.*

```sh
curl -fsSL https://isabellaherman.github.io/KISS/install.sh | sh
```

Linux (x86_64 and aarch64, glibc 2.17+ or musl) and macOS. The binary has no
runtime dependencies: TLS root certificates and a fallback font are built in,
so it works on a bare server over SSH.

## Use

```sh
kiss example.com             # takes over the terminal
kiss localhost:3000          # your dev server (also on the far side of SSH)
kiss rust terminal browser   # anything that is not an address is a search
kiss -t example.com          # open in a new tab of the same session
```

| Key | Action |
| --- | --- |
| `Ctrl+L` | edit the address |
| `Ctrl+R` | reload |
| `Alt+←` / `Alt+→` | back / forward |
| `Alt+plus` / `Alt+minus` / `Alt+0` | zoom in / out / reset |
| `Tab` / `Shift+Tab` | next / previous link or field |
| arrows, `PgUp` / `PgDn`, `Space`, wheel | scroll |
| `Ctrl+Q` | quit |

Options: `--blocks`, `--kitty`, `--iterm` force a drawing method (the default
is detected), `--zoom N`, `--fps N`. `kiss --selftest URL` loads a page without
a terminal and prints timings; `kiss --dump URL` also prints the first screen
as text, the way block mode shows it.

## How it draws

- **Real pixels** where the terminal supports the kitty graphics protocol
  (kitty, Ghostty, iTerm2 3.6+). The page is split into tiles and only tiles
  that changed are sent, zlib-compressed.
- **iTerm2 inline images** as a second choice in iTerm2 / WezTerm.
- **Colour blocks and real text** everywhere else (GNOME Terminal, Alacritty,
  Terminal.app, ...): boxes and images are drawn as quadrant glyphs, 2x4
  pixels per cell, and the page's text is written as ordinary terminal
  characters, so it is as sharp as the rest of your terminal. To make that
  possible, pages are laid out with one monospace font at one size in this
  mode. Only cells that changed are rewritten.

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

## `kiss -t`: a new tab in the same session

Terminal emulators have no escape sequence for "open a tab", so their own
tabs cannot be reached from the far side of an SSH connection. Multiplexers
can, because they run on the same host as `kiss`. Inside tmux or zellij,
`kiss -t URL` opens a new tab in the same directory and keeps your shell free.
Outside them it currently opens in place; built-in tabs are next on the
roadmap.

## Roadmap

1. Built-in tabs for `kiss -t` when no multiplexer is running.
2. Optional full engine (Servo, with JavaScript) as a separate helper, on demand.
3. Sixel output.

## Build

```sh
cargo build --release          # needs the Rust version in rust-toolchain.toml
cargo test
```

Portable Linux binaries are cross-compiled with
[cargo-zigbuild](https://github.com/rust-cross/cargo-zigbuild); see
`.github/workflows/build.yml`.

## Layout

```
crates/kiss/src/
  term/     raw mode, input parser, capability detection
  paint/    block, kitty and iTerm2 painters
  engine/   engine interface, Blitz engine, networking
  ui/       address bar and status line
  app.rs    event loop, history, frame pacing
  tabs.rs   kiss -t
tools/      pty harness used to test the real binary
site/       GitHub Pages: landing page and install.sh
spikes/     throwaway experiments that validated the design
```

## Credits

Built on Blitz, Stylo, Taffy, Parley, vello and rustls. The bundled fallback
font is DejaVu (Bitstream Vera licence). The terminal rendering approach
follows [Carbonyl](https://github.com/fathyb/carbonyl).
