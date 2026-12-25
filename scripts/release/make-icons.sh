#!/usr/bin/env bash
# Render the icons from design/assets/logo (written by gen.py there):
#   packaging/icons: PNG 16 to 1024 (Linux hicolor, AppImage, deb), ndm.ico (Windows), ndm.icns (macOS);
#   the browser extension's icons and the desktop app's notification picture.
# Tools: Chrome or Chromium (used only as a renderer) and ImageMagick. The files are committed,
# so a release does not need this script; rerun it when the logo changes.
set -euo pipefail
cd "$(dirname "$0")/../.."
OUT=packaging/icons
CHROME=$(command -v google-chrome || command -v chromium || command -v chromium-browser)
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
python3 - "$TMP/page.html" <<'PY'
import base64, json, sys
logo = "design/assets/logo/"
def data(name): return "data:image/svg+xml;base64," + base64.b64encode(open(logo + name, "rb").read()).decode()
# Up to 32 px the mark is drawn larger on its tile.
jobs = [(s, data("ndm-app-icon-small.svg" if s <= 32 else "ndm-app-icon.svg")) for s in (16, 32, 48, 64, 128, 256, 512, 1024)]
open(sys.argv[1], "w").write("""<pre id=o></pre><script>(async()=>{let r={};for(const [s,u] of %s){
const i=new Image();i.src=u;await i.decode();const c=document.createElement('canvas');c.width=c.height=s;
c.getContext('2d').drawImage(i,0,0,s,s);r[s]=c.toDataURL().split(',')[1]}o.textContent='@@'+JSON.stringify(r)+'@@'})()</script>""" % json.dumps(jobs))
PY
"$CHROME" --headless=new --disable-gpu --user-data-dir="$TMP/profile" --virtual-time-budget=10000 \
  --dump-dom "file://$TMP/page.html" > "$TMP/dom" 2>/dev/null
python3 - "$TMP/dom" "$OUT" <<'PY'
import base64, json, struct, sys
png = {int(s): base64.b64decode(d) for s, d in json.loads(open(sys.argv[1]).read().split("@@")[1]).items()}
out = sys.argv[2]
for s, d in png.items():
    open(f"{out}/ndm-{s}.png", "wb").write(d)
for s in (16, 32, 48, 128):
    open(f"apps/browser-ext/src/icons/ndm-{s}.png", "wb").write(png[s])
open("crates/ndm-desktop/assets/ndm-notification.png", "wb").write(png[48])
# ICNS is a list of (type, PNG) chunks; ImageMagick cannot write it.
chunks = b"".join(t + struct.pack(">I", len(png[s]) + 8) + png[s] for t, s in ((b"ic07", 128), (b"ic08", 256), (b"ic09", 512), (b"ic10", 1024)))
open(f"{out}/ndm.icns", "wb").write(b"icns" + struct.pack(">I", len(chunks) + 8) + chunks)
PY
convert "$OUT"/ndm-{16,32,48,64,128,256}.png "$OUT/ndm.ico"
ls -l "$OUT"
