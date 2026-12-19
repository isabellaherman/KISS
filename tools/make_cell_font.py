#!/usr/bin/env python3
"""Build engines/servo/assets/kiss-cell.ttf, the font the full engine lays text
out with when the terminal shows page text as characters (block mode).

Every character maps to an empty glyph exactly half an em wide (a full em for
wide East Asian characters, nothing for combining marks). Laid out at a font
size of two cell widths, each character therefore covers exactly one terminal
cell (or two), the engine paints no glyph pixels at all, and it works on
machines that have no fonts installed. The terminal draws the real characters.

There is a bold face too, identical but for its name and weight: without one
the engine fakes bold by widening every character, which breaks the grid.

Needs fontTools:  python3 -m pip install fonttools
usage: make_cell_font.py REGULAR.ttf BOLD.ttf
"""
import sys
import unicodedata

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib.tables._c_m_a_p import CmapSubtable

UPEM = 1000
GLYPHS = {".notdef": 500, "cell": 500, "wide": 1000, "zero": 0}


# Characters two cells wide. engines/servo/src/text.js has the same list (WIDE).
WIDE = [
    (0x1100, 0x115F), (0x2E80, 0x303E), (0x3041, 0x33FF), (0x3400, 0x4DBF), (0x4E00, 0x9FFF),
    (0xA000, 0xA4CF), (0xAC00, 0xD7A3), (0xF900, 0xFAFF), (0xFE30, 0xFE4F), (0xFF00, 0xFF60),
    (0xFFE0, 0xFFE6), (0x1F300, 0x1F64F), (0x1F900, 0x1F9FF), (0x20000, 0x3FFFD),
]


def glyph_for(cp):
    # Combining marks and format characters take no room; text.js: ZERO.
    if unicodedata.category(chr(cp)) in ("Mn", "Me", "Cf"):
        return "zero"
    if any(lo <= cp <= hi for lo, hi in WIDE):
        return "wide"
    return "cell"


def build(out, bold):
    fb = FontBuilder(UPEM, isTTF=True)
    fb.setupGlyphOrder(list(GLYPHS))
    # FontBuilder wants a character map; the real one replaces it below.
    fb.setupCharacterMap({0x20: "cell"})
    empty = TTGlyphPen(None).glyph()
    fb.setupGlyf({name: empty for name in GLYPHS})
    fb.setupHorizontalMetrics({name: (advance, 0) for name, advance in GLYPHS.items()})
    fb.setupHorizontalHeader(ascent=800, descent=-200)
    style = "Bold" if bold else "Regular"
    # The PostScript name is not optional in practice: macOS invents one for a
    # font without it, and a browser that opens local fonts by that name then
    # gets some other font back.
    fb.setupNameTable({
        "familyName": "KISS Cell",
        "styleName": style,
        "uniqueFontIdentifier": f"KISS Cell {style}",
        "fullName": "KISS Cell" + (" Bold" if bold else ""),
        "psName": f"KISSCell-{style}",
    })
    fb.setupOS2(
        sTypoAscender=800, sTypoDescender=-200, sTypoLineGap=0, usWinAscent=800, usWinDescent=200,
        usWeightClass=700 if bold else 400, fsSelection=0x20 if bold else 0x40,
    )
    fb.font["head"].macStyle = 1 if bold else 0
    fb.setupPost(isFixedPitch=1)

    # Format 13 maps whole ranges to one glyph, which is exactly what is needed.
    full = CmapSubtable.newSubtable(13)
    full.platformID, full.platEncID, full.language = 3, 10, 0
    full.cmap = {cp: glyph_for(cp) for cp in range(0x20, 0x110000) if not 0xD800 <= cp <= 0xDFFF}
    # A plain table for the few programs that only read format 4: Latin-1.
    basic = CmapSubtable.newSubtable(4)
    basic.platformID, basic.platEncID, basic.language = 3, 1, 0
    basic.cmap = {cp: "cell" for cp in range(0x20, 0x100)}
    fb.font["cmap"].tables = [basic, full]

    fb.save(out)


if __name__ == "__main__":
    build(sys.argv[1], bold=False)
    build(sys.argv[2], bold=True)
