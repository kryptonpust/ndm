# Logo

An N in three parts: two bars, and the piece between them on its way down. NDM fetches a file in parts. The name in full is Naive Download Manager; in running text it is NDM.

`gen.py` writes every file here and the Android drawables; then `scripts/release/make-icons.sh` renders the PNG, ICO and ICNS files. Never edit the results.

| File | Use |
|---|---|
| `ndm-app-icon.svg` | Launcher, dock and store icon: white bars and an amber piece `#ffc65c` on blue `#2a50e8`, the app's accent |
| `ndm-app-icon-small.svg` | The same with a larger mark, for 32 px and less |
| `ndm-lockup.svg`, `-on-dark` | Mark and wordmark, for headers and documents |
| `ndm-mark.svg`, `-on-dark` | The mark in one colour, 48 px and up; the app's title bar tints it |
| `ndm-wordmark.svg`, `-on-dark` | "ndm" alone, where the mark is nearby |
| `ndm-mark-small.svg`, `small/` | One colour, under 48 px: the tray and Android's status bar |

The small mark has square corners, sides on whole pixels and a margin of an eighth. Use the file of the size you need; do not scale one to another size. `-on-dark` is for dark panels such as GNOME's top bar. `crates/ndm-desktop/src/mark.rs` draws the same for the tray, and a test keeps the two in step.
