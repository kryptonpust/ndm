#!/usr/bin/env python3
"""Writes every drawing of the NDM logo: an N in three parts, the middle one on its way down.

    python3 design/assets/logo/gen.py      # the SVGs and the Android drawables
    scripts/release/make-icons.sh          # then the PNG, ICO and ICNS files

The small mark's layout is also in crates/ndm-desktop/src/mark.rs; a test there compares them.
"""
import os

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.join(HERE, "../../..")
INK, LIGHT, BLUE, WHITE, AMBER = "#18181a", "#ededee", "#2a50e8", "#ffffff", "#ffc65c"
SIZES = [16, 22, 24, 32, 48]

# On a square of 100: two bars and the piece between them, all with corners of 4.
BARS = "M12 8H26A4 4 0 0 1 30 12V88A4 4 0 0 1 26 92H12A4 4 0 0 1 8 88V12A4 4 0 0 1 12 8Z" \
       "M74 8H88A4 4 0 0 1 92 12V88A4 4 0 0 1 88 92H74A4 4 0 0 1 70 88V12A4 4 0 0 1 74 8Z"
PIECE = "M44.8 11.2L60.6 36.2A9 9 0 0 1 62 41V87.6A3.7 3.7 0 0 1 55.2 89.6L39.4 64.6A9 9 0 0 1 38 59.8V13.2A3.7 3.7 0 0 1 44.8 11.2Z"


def out(path, text):
    with open(os.path.join(ROOT, path), "w") as f:
        f.write(text)


def svg(w, h, body, label="NDM"):
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{w}" height="{h}" '
            f'role="img" aria-label="{label}"><title>{label}</title>{body}</svg>\n')


def mark(bars, piece):
    return f'<path d="{BARS}" fill="{bars}"/><path d="{PIECE}" fill="{piece}"/>'


def word(c):
    return (f'<g fill="none" stroke="{c}" stroke-width="6"><path d="M3 13V40M3 25A10.5 10.5 0 0 1 24 25V40"/>'
            '<circle cx="42" cy="28" r="10"/><path d="M52 0V40"/>'
            '<path d="M65 13V40M65 25A9 9 0 0 1 83 25V40M83 25A9 9 0 0 1 101 25V40"/></g>')


def tile(scale):
    at = round((512 - 100 * scale) / 2, 2)
    return svg(512, 512, f'<rect width="512" height="512" rx="112" fill="{BLUE}"/>'
               f'<g transform="translate({at} {at}) scale({scale})">{mark(WHITE, AMBER)}</g>', "NDM app icon")


def num(v):
    return f"{v:.3f}".rstrip("0").rstrip(".")


def small(s):
    """Bars as (x, y, w, h) and the piece's corners, for a square of s px; all sides upright on pixels."""
    pad = (s + 4) // 8
    n = s - 2 * pad
    bar, gap = n // 4, max(1, (n + 6) // 12)
    a, b = pad + bar + gap, pad + n - bar - gap
    bars = [(pad, pad, bar, n), (pad + n - bar, pad, bar, n)]
    return bars, [(a, pad), (b, pad + n / 3), (b, pad + n), (a, pad + n - n / 3)]


def small_svg(s, c):
    bars, piece = small(s)
    rects = "".join(f'<rect x="{x}" y="{y}" width="{w}" height="{h}"/>' for x, y, w, h in bars)
    points = " ".join(f"{x},{num(y)}" for x, y in piece)
    return svg(s, s, f'<g fill="{c}">{rects}<polygon points="{points}"/></g>')


def vector(size, view, body, note=""):
    return (f'<?xml version="1.0" encoding="utf-8"?>\n<!-- Written by design/assets/logo/gen.py. {note}-->\n'
            f'<vector xmlns:android="http://schemas.android.com/apk/res/android" android:width="{size}dp" '
            f'android:height="{size}dp" android:viewportWidth="{view}" android:viewportHeight="{view}">\n{body}</vector>\n')


D = "design/assets/logo"
for name, c in (("", INK), ("-on-dark", LIGHT)):
    out(f"{D}/ndm-mark{name}.svg", svg(100, 100, mark(c, c)))
    out(f"{D}/ndm-wordmark{name}.svg", svg(105, 40, word(c)))
    out(f"{D}/ndm-mark-small{name}.svg", small_svg(32, c))
    for s in SIZES:
        out(f"{D}/small/ndm-mark-small-{s}{name}.svg", small_svg(s, c))
for name, c, bars, piece in (("", INK, BLUE, "#d98a00"), ("-on-dark", LIGHT, LIGHT, AMBER)):
    out(f"{D}/ndm-lockup{name}.svg",
        svg(166, 44, f'<g transform="scale(.44)">{mark(bars, piece)}</g><g transform="translate(60 4)">{word(c)}</g>'))
out(f"{D}/ndm-app-icon.svg", tile(3.1))
out(f"{D}/ndm-app-icon-small.svg", tile(3.9))
out("crates/ndm-desktop/assets/ndm-desktop.svg", tile(3.1))
out("crates/ndm-desktop/assets/ndm-mark.svg", svg(100, 100, mark(INK, INK)))

RES = "apps/android/app/src/main/res"
for name, bars, piece in (("foreground", WHITE, AMBER), ("monochrome", LIGHT, LIGHT)):
    paths = "".join(f'        <path android:fillColor="{c}" android:pathData="{d}" />\n' for c, d in ((bars, BARS), (piece, PIECE)))
    out(f"{RES}/drawable/ic_launcher_{name}.xml",
        vector(108, 108, '    <group android:translateX="30" android:translateY="30" android:scaleX="0.48" '
               f'android:scaleY="0.48">\n{paths}    </group>\n'))
bars, piece = small(24)
d = "".join(f"M{x},{y}h{w}v{h}h-{w}z" for x, y, w, h in bars) + "M" + "L".join(f"{x},{num(y)}" for x, y in piece) + "z"
out(f"{RES}/drawable/ic_mark.xml",
    vector(24, 24, f'    <path android:fillColor="#FFFFFFFF" android:pathData="{d}" />\n', "For the status bar and the tile. "))
