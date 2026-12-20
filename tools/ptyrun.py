#!/usr/bin/env python3
"""Dev tool: run kiss inside a pseudo-terminal, answer its capability queries,
send scripted input, and save everything it wrote.

usage: ptyrun.py OUT.bin ROWS COLS [--kitty CELLW CELLH | --old-iterm PTW PTH SCALE] [--keys 'spec'] [--wait S] -- kiss args...
--kitty answers like a terminal with the kitty graphics protocol and cells of CELLW x CELLH pixels.
--old-iterm answers like iTerm2 3.4: no kitty graphics, sixel, cells of PTW x PTH points on a display
of SCALE, a window size in the kernel that includes margins, and its own cell-size report.
keys spec: comma separated; 'wait:1.5', 'pgdn', 'pgup', 'down', 'click:COL:ROW', 'text:abc', 'enter', 'ctrl-l',
'ctrl-bslash', 'resize:ROWS:COLS', 'snap:FILE' (save what was captured so far)
"""
import fcntl, os, pty, select, struct, sys, termios, time

def main():
    argv = sys.argv[1:]
    sep = argv.index("--")
    opts, cmd = argv[:sep], argv[sep + 1:]
    out_path, rows, cols = opts[0], int(opts[1]), int(opts[2])
    kitty, iterm, keys, wait = None, None, [], 4.0
    i = 3
    while i < len(opts):
        if opts[i] == "--kitty":
            kitty = (int(opts[i + 1]), int(opts[i + 2])); i += 3
        elif opts[i] == "--old-iterm":
            iterm = (float(opts[i + 1]), float(opts[i + 2]), float(opts[i + 3])); i += 4
        elif opts[i] == "--keys":
            keys = opts[i + 1].split(","); i += 2
        elif opts[i] == "--wait":
            wait = float(opts[i + 1]); i += 2
        else:
            raise SystemExit("bad option " + opts[i])

    pid, fd = pty.fork()
    if pid == 0:
        os.environ["TERM"] = "xterm-256color"
        os.environ["COLORTERM"] = "truecolor"
        for var in ("TMUX", "ZELLIJ", "TERM_PROGRAM", "LC_TERMINAL"):
            os.environ.pop(var, None)
        os.execvp(cmd[0], cmd)
    def pixels(rows, cols):
        if kitty:
            return cols * kitty[0], rows * kitty[1]
        if iterm:
            # The view in device pixels: the cells, 5 pt of margin on each side,
            # 2 pt above and below, and most of a row left over by a zoomed window.
            w, h, scale = iterm
            return int((cols * w + 10) * scale), int((rows * h + 4 + h - 1) * scale)
        return 0, 0
    xpx, ypx = pixels(rows, cols)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, xpx, ypx))

    captured = bytearray()
    answered = False
    CELL_QUERY = b"\x1b]1337;ReportCellSize\x1b\\"
    def pump(seconds):
        nonlocal answered
        end = time.time() + seconds
        while True:
            left = end - time.time()
            if left <= 0:
                return True
            r, _, _ = select.select([fd], [], [], left)
            if not r:
                return True
            try:
                data = os.read(fd, 65536)
            except OSError:
                return False
            if not data:
                return False
            captured.extend(data)
            if not answered and b"\x1b[c" in captured:
                answered = True
                reply = b""
                if kitty:
                    reply += b"\x1b_Gi=31;OK\x1b\\" + b"\x1b[6;%d;%dt" % (kitty[1], kitty[0])
                if iterm:
                    # iTerm2 3.4 answers 14t with its window in points, title bar included.
                    w, h, scale = iterm
                    reply += b"\x1b[4;%d;%dt" % (int(rows * h) + 60, int(cols * w) + 10)
                reply += b"\x1b[?62;4c" if iterm else b"\x1b[?62;c"
                os.write(fd, reply)
            if iterm:
                # Only the new bytes (and a query split across two reads) need looking at.
                recent = captured[-(len(data) + len(CELL_QUERY)):]
                for _ in range(recent.count(CELL_QUERY) if answered else 0):
                    os.write(fd, b"\x1b]1337;ReportCellSize=%g;%g;%g\x1b\\" % (iterm[1], iterm[0], iterm[2]))

    KEYS = {"pgdn": b"\x1b[6~", "pgup": b"\x1b[5~", "down": b"\x1b[B", "up": b"\x1b[A", "enter": b"\r",
            "ctrl-l": b"\x0c", "ctrl-bslash": b"\x1c", "ctrl-q": b"\x11", "ctrl-d": b"\x04", "ctrl-r": b"\x12", "tab": b"\t", "esc": b"\x1b", "end": b"\x1b[F", "home": b"\x1b[H",
            "alt-left": b"\x1b[1;3D", "alt-right": b"\x1b[1;3C", "wheel-down": b"\x1b[<65;10;10M", "wheel-up": b"\x1b[<64;10;10M"}
    alive = pump(wait)
    for key in keys:
        if not alive:
            break
        if key.startswith("wait:"):
            alive = pump(float(key[5:])); continue
        if key.startswith("click:"):
            _, c, r = key.split(":")
            os.write(fd, b"\x1b[<0;%d;%dM\x1b[<0;%d;%dm" % (int(c) + 1, int(r) + 1, int(c) + 1, int(r) + 1))
        elif key.startswith("move:"):
            _, c, r = key.split(":")
            os.write(fd, b"\x1b[<35;%d;%dM" % (int(c) + 1, int(r) + 1))
        elif key.startswith("text:"):
            os.write(fd, key[5:].encode())
        elif key.startswith("resize:"):
            _, r, c = key.split(":")
            rows, cols = int(r), int(c)
            xpx, ypx = pixels(rows, cols)
            fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, xpx, ypx))
        elif key.startswith("snap:"):
            open(key[5:], "wb").write(bytes(captured))
        elif key == "mark":
            captured.extend(b"\x00MARK\x00")
        else:
            os.write(fd, KEYS[key])
        alive = pump(0.4)
    before_quit = len(captured)
    if alive:
        os.write(fd, b"\x11")  # Ctrl-Q
        pump(2.0)
    try:
        _, status = os.waitpid(pid, os.WNOHANG)
    except ChildProcessError:
        status = 0
    open(out_path, "wb").write(bytes(captured[:before_quit]))
    open(out_path + ".tail", "wb").write(bytes(captured[before_quit:]))
    print(f"captured {before_quit} bytes (+{len(captured) - before_quit} on exit), exit status {status}")

main()
