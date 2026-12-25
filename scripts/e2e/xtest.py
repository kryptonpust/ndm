#!/usr/bin/env python3
"""Drive an X11 display with XTEST (no xdotool needed).

  xtest.py key ctrl+n | Return | space | Escape      press a key (with modifiers)
  xtest.py type "text"                               type text
  xtest.py click X Y                                 left click
  xtest.py rclick X Y                                right click
  xtest.py move X Y
  xtest.py scroll X Y N                              mouse wheel (N > 0 down)
"""
import ctypes, os, sys, time

# XTEST injects real input events. Only ever aim it at a private Xvfb (:77..:79),
# never at a user's desktop session (that raises a remote-interaction prompt).
if os.environ.get("DISPLAY", "") not in (":77", ":78", ":79"):
    sys.exit("refusing to inject input: DISPLAY must be a private Xvfb (:77, :78 or :79)")

x11 = ctypes.CDLL("libX11.so.6")
xtst = ctypes.CDLL("libXtst.so.6")
x11.XOpenDisplay.restype = ctypes.c_void_p
x11.XStringToKeysym.restype = ctypes.c_ulong
x11.XKeysymToKeycode.restype = ctypes.c_ubyte
x11.XKeysymToKeycode.argtypes = [ctypes.c_void_p, ctypes.c_ulong]
d = x11.XOpenDisplay(None)
if not d:
    sys.exit("cannot open display")

NAMES = {" ": "space", "/": "slash", ".": "period", "-": "minus", "=": "equal"}
# characters on a shifted key: (unshifted key name)
SHIFTED = {":": "semicolon", "?": "slash", "&": "7", "_": "minus", "~": "grave", "%": "5", "+": "equal"}


def code(name):
    ks = x11.XStringToKeysym(name.encode())
    kc = x11.XKeysymToKeycode(d, ks)
    if not kc:
        sys.exit(f"no keycode for {name}")
    return kc


def tap(name, mods=()):
    for m in mods:
        xtst.XTestFakeKeyEvent(d, code(m), 1, 0)
    xtst.XTestFakeKeyEvent(d, code(name), 1, 0)
    xtst.XTestFakeKeyEvent(d, code(name), 0, 0)
    for m in reversed(mods):
        xtst.XTestFakeKeyEvent(d, code(m), 0, 0)
    x11.XFlush(d)
    time.sleep(0.03)


cmd = sys.argv[1]
if cmd == "key":
    parts = sys.argv[2].split("+")
    mods = {"ctrl": "Control_L", "shift": "Shift_L", "alt": "Alt_L"}
    tap(parts[-1], [mods[p] for p in parts[:-1]])
elif cmd == "type":
    for ch in sys.argv[2]:
        if ch in SHIFTED:
            tap(SHIFTED[ch], ["Shift_L"])
        elif ch.isupper():
            tap(ch.lower(), ["Shift_L"])
        else:
            tap(NAMES.get(ch, ch))
elif cmd == "scroll":
    # scroll X Y N: wheel ticks at X,Y; positive N scrolls down
    x, y, n = int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4])
    xtst.XTestFakeMotionEvent(d, -1, x, y, 0)
    for _ in range(abs(n)):
        b = 5 if n > 0 else 4
        xtst.XTestFakeButtonEvent(d, b, 1, 0)
        xtst.XTestFakeButtonEvent(d, b, 0, 0)
        x11.XFlush(d)
        time.sleep(0.05)
elif cmd in ("click", "rclick", "move"):
    x, y = int(sys.argv[2]), int(sys.argv[3])
    xtst.XTestFakeMotionEvent(d, -1, x, y, 0)
    if cmd in ("click", "rclick"):
        b = 1 if cmd == "click" else 3
        xtst.XTestFakeButtonEvent(d, b, 1, 0)
        xtst.XTestFakeButtonEvent(d, b, 0, 0)
    x11.XFlush(d)
    time.sleep(0.05)
x11.XCloseDisplay(d)
