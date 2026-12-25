#!/usr/bin/env python3
"""Lucide SVGs (ISC) -> Android vector drawables `ic_<name>.xml`.

Sources: the desktop app's icons and `tools/lucide/` for those only Android needs.
Only icons the app names (`R.drawable.ic_...`) are written. Run from anywhere: python3 apps/android/tools/icons.py
"""
import pathlib
import re
import xml.etree.ElementTree as ET

HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[2]
OUT = HERE.parent / "app/src/main/res/drawable"


def f(v):
    return f"{float(v):g}"


def rounded_rect(x, y, w, h, r):
    if r == 0:
        return f"M{f(x)},{f(y)}h{f(w)}v{f(h)}h{f(-w)}z"
    a = f"a{f(r)},{f(r)} 0 0 1"
    return (
        f"M{f(x + r)},{f(y)}h{f(w - 2 * r)}{a} {f(r)},{f(r)}v{f(h - 2 * r)}{a} {f(-r)},{f(r)}"
        f"h{f(2 * r - w)}{a} {f(-r)},{f(-r)}v{f(2 * r - h)}{a} {f(r)},{f(-r)}z"
    )


def path_of(e):
    tag = e.tag.split("}")[-1]
    n = lambda k, d=0: float(e.get(k, d))
    if tag == "path":
        return e.get("d")
    if tag == "rect":
        return rounded_rect(n("x"), n("y"), n("width"), n("height"), n("rx", e.get("ry", 0)))
    if tag == "circle":
        x, y, r = n("cx"), n("cy"), n("r")
        return f"M{f(x - r)},{f(y)}a{f(r)},{f(r)} 0 1 0 {f(2 * r)},0a{f(r)},{f(r)} 0 1 0 {f(-2 * r)},0"
    if tag == "line":
        return f"M{f(n('x1'))},{f(n('y1'))}L{f(n('x2'))},{f(n('y2'))}"
    if tag in ("polyline", "polygon"):
        p = e.get("points").replace(",", " ").split()
        pts = [f"{f(p[i])},{f(p[i + 1])}" for i in range(0, len(p), 2)]
        return "M" + "L".join(pts) + ("z" if tag == "polygon" else "")
    raise SystemExit(f"unknown element {tag}")


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    sources = {}
    for d in (HERE / "lucide", ROOT / "crates/ndm-desktop/assets/icons"):
        for svg in sorted(d.glob("*.svg")):
            sources[svg.stem] = svg
    code = "".join(p.read_text() for p in (HERE.parent / "app/src/main/java").rglob("*.kt"))
    used = set(re.findall(r"R\.drawable\.ic_(\w+)", code))
    sources = {n: s for n, s in sources.items() if n.replace("-", "_") in used}
    for old in OUT.glob("ic_*.xml"):
        if "Lucide" in old.read_text():
            old.unlink()
    for name, svg in sorted(sources.items()):
        root = ET.parse(svg).getroot()
        paths = "".join(
            f'    <path android:pathData="{path_of(e)}" android:strokeColor="#FF000000" '
            'android:strokeWidth="1.75" android:strokeLineCap="round" android:strokeLineJoin="round" />\n'
            for e in root
        )
        (OUT / f"ic_{name.replace('-', '_')}.xml").write_text(
            "<!-- Lucide (ISC), made by apps/android/tools/icons.py -->\n"
            '<vector xmlns:android="http://schemas.android.com/apk/res/android" android:width="24dp" '
            'android:height="24dp" android:viewportWidth="24" android:viewportHeight="24">\n'
            f"{paths}</vector>\n"
        )
    print(f"{len(sources)} icons")


if __name__ == "__main__":
    main()
