#!/usr/bin/env python3
"""Dev tool: run kiss inside a pseudo-terminal, answer its capability queries,
send scripted input, and save everything it wrote.

usage: ptyrun.py OUT.bin ROWS COLS [--kitty CELLW CELLH] [--keys 'spec'] [--wait S] -- kiss args...
keys spec: comma separated; 'wait:1.5', 'pgdn', 'pgup', 'down', 'click:COL:ROW', 'text:abc', 'enter', 'ctrl-l',
'ctrl-bslash', 'resize:ROWS:COLS', 'snap:FILE' (save what was captured so far)
"""
import fcntl, os, pty, select, struct, sys, termios, time

def main():
    argv = sys.argv[1:]
    sep = argv.index("--")
    opts, cmd = argv[:sep], argv[sep + 1:]
    out_path, rows, cols = opts[0], int(opts[1]), int(opts[2])
    kitty, keys, wait = None, [], 4.0
    i = 3
    while i < len(opts):
        if opts[i] == "--kitty":
            kitty = (int(opts[i + 1]), int(opts[i + 2])); i += 3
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
    xpx, ypx = (cols * kitty[0], rows * kitty[1]) if kitty else (0, 0)
    fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, xpx, ypx))

    captured = bytearray()
    answered = False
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
                reply += b"\x1b[?62;c"
                os.write(fd, reply)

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
            xpx, ypx = (cols * kitty[0], rows * kitty[1]) if kitty else (0, 0)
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
