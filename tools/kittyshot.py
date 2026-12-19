#!/usr/bin/env python3
"""Dev tool: rebuild the picture a kitty-graphics terminal would show from a
capture made by ptyrun.py. usage: kittyshot.py capture.bin ROWS COLS CELLW CELLH out.png"""
import base64, re, sys, zlib
from PIL import Image

data = open(sys.argv[1], "rb").read()
rows, cols, cw, ch = map(int, sys.argv[2:6])
canvas = Image.new("RGB", (cols * cw, rows * ch), "#333")
token = re.compile(rb"\x1b\[(\d+);(\d+)H|\x1b_G([^;\x1b]*);?([^\x1b]*)\x1b\\")
cursor, pending, images, total = (0, 0), None, 0, 0
for m in token.finditer(data):
    if m.group(1):
        cursor = (int(m.group(1)) - 1, int(m.group(2)) - 1)
        continue
    keys = dict(kv.split(b"=") for kv in m.group(3).split(b",") if b"=" in kv)
    if keys.get(b"a") == b"d":
        continue
    if b"a" in keys:
        pending = {"keys": keys, "data": bytearray(), "at": cursor}
    pending["data"] += m.group(4)
    if keys.get(b"m") == b"0":
        k = pending["keys"]
        raw = zlib.decompress(base64.b64decode(bytes(pending["data"])))
        w, h = int(k[b"s"]), int(k[b"v"])
        tile = Image.frombytes("RGB", (w, h), raw)
        assert (w, h) == (int(k[b"c"]) * cw, int(k[b"r"]) * ch), "tile pixels must match its cells"
        canvas.paste(tile, (pending["at"][1] * cw, pending["at"][0] * ch))
        images += 1
        total += len(pending["data"])
canvas.save(sys.argv[6])
print(f"{images} tile transmissions, {total/1024:.0f} KB of base64 payload, {len(data)/1024:.0f} KB total output")
