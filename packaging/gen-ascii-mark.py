#!/usr/bin/env python3
"""Regenerate the ASCII mark baked into packaging/install.sh.

Input: the brand mark PNG (a dark mark on transparency), e.g. the brand
assets' soul-mark-light.png. It is not committed here; point this at the
current mark when it changes. Output: the four `art_*` shell functions, which
replace the matching block in install.sh. Dev tool, never run at install time.

    python3 packaging/gen-ascii-mark.py path/to/soul-mark-light.png
"""
import sys
from PIL import Image

ROWS_WIDE, ROWS_MED, ASPECT, THRESH = 12, 9, 0.5, 60


def intensity(img):
    img = img.convert("RGBA")
    g, a = img.convert("L"), img.getchannel("A")
    w, h = img.size
    pg, pa = g.load(), a.load()
    out = Image.new("L", (w, h))
    po = out.load()
    for y in range(h):
        for x in range(w):
            po[x, y] = int(255 * (pa[x, y] / 255) * ((255 - pg[x, y]) / 255))
    bb = out.getbbox()
    return out.crop(bb) if bb else out


def badge(img, rows, ch):
    iw, ih = img.size
    cols = max(1, round(rows / ASPECT * (iw / ih)))
    s = img.resize((cols, rows), Image.LANCZOS).load()
    lines = ["".join(ch if s[x, y] >= THRESH else " " for x in range(cols)).rstrip()
             for y in range(rows)]
    while lines and not lines[0].strip():
        lines.pop(0)
    while lines and not lines[-1].strip():
        lines.pop()
    w = max(len(ln) for ln in lines)
    return [ln.ljust(w) for ln in lines]


def emit(name, lines):
    print(f"{name}() {{ cat <<'ART'")
    for ln in lines:
        print(ln)
    print("ART")
    print("}")


def main():
    if len(sys.argv) != 2:
        sys.exit("usage: gen-ascii-mark.py path/to/mark.png")
    img = intensity(Image.open(sys.argv[1]))
    emit("art_wide_utf8", badge(img, ROWS_WIDE, "█"))
    emit("art_wide_ascii", badge(img, ROWS_WIDE, "#"))
    emit("art_med_utf8", badge(img, ROWS_MED, "█"))
    emit("art_med_ascii", badge(img, ROWS_MED, "#"))


if __name__ == "__main__":
    main()
