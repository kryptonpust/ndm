#!/usr/bin/env bash
# Real-browser end-to-end check of the browser extension (run it ON the build host, from the repo root):
#   scripts/e2e/browser-ext.sh
# Needs: a built debug `ndm` (cargo build -p ndm-cli), python3, Node >= 22, and a Chromium that
# still honours --load-extension (Playwright's Chromium does; branded Chrome >= 137 does not).
# Everything lives under one /tmp directory: private NDM_HOME and daemon, throwaway browser
# profiles (the native host manifest is installed into the profile, never into the real
# per-user locations), range server on loopback. Removed at the end (KEEP=1 keeps it).
# The browsers run with --no-sandbox (override with CHROME_FLAGS=) because the build host forbids
# unprivileged user namespaces; they only ever load pages from loopback servers started here.
set -eu
cd "$(dirname "$0")/../.."
ROOT=$PWD
NDM=${NDM:-$ROOT/target/debug/ndm}
CHROME=${CHROME:-$(ls -d "$HOME"/.cache/ms-playwright/chromium-*/chrome-linux/chrome | tail -1)}
NODE=${NODE:-$(command -v node || echo "$HOME/.local/node/bin/node")}
SHOTS_DIR=${SHOTS_DIR:-}

T=$(mktemp -d /tmp/ndm-ext-e2e.XXXXXX)
export NDM_HOME=$T/h
PIDS=()
cleanup() {
  for p in "${PIDS[@]:-}"; do [ -n "$p" ] && kill "$p" 2>/dev/null || true; done
  "$NDM" daemon stop >/dev/null 2>&1 || true
  sleep 0.5
  [ "${KEEP:-0}" = 1 ] || rm -rf "$T"
}
trap cleanup EXIT

EXT_ID=$(sed -n 's/.*pub const CHROME_DEV_ID: &str = "\([a-p]*\)";.*/\1/p' crates/ndm-cli/src/native_host/install.rs)
[ -n "$EXT_ID" ] || { echo "cannot read the extension id" >&2; exit 2; }
BASE=$((20000 + $$ % 20000))
RANGE_PORT=$BASE CDP_PORT=$((BASE + 1)) NOHOST_CDP_PORT=$((BASE + 2)) COOKIE_CDP_PORT=$((BASE + 3))

"$NODE" apps/browser-ext/build.mjs chromium
EXT=$ROOT/apps/browser-ext/dist/chromium

python3 scripts/e2e/rangeserver.py "$RANGE_PORT" 4000000 &
PIDS+=($!)

mkdir -p "$T/profile/NativeMessagingHosts" "$T/profile2" "$T/ndm-dl" "$T/browser-dl"
"$NDM" native-host install --browser chromium --dir "$T/profile/NativeMessagingHosts"
# Nobody can click the browser's permission prompt in a headless run, so a second copy of the
# extension asks for the cookie access up front.
mkdir -p "$T/profile3/NativeMessagingHosts"
"$NDM" native-host install --browser chromium --dir "$T/profile3/NativeMessagingHosts"
cp -r "$EXT" "$T/ext-cookies"
"$NODE" -e 'const fs = require("fs"), f = process.argv[1], m = JSON.parse(fs.readFileSync(f));
m.permissions.push("cookies"); m.host_permissions = ["http://127.0.0.1/*"];
fs.writeFileSync(f, JSON.stringify(m));' "$T/ext-cookies/manifest.json"
"$NDM" list >/dev/null # starts the daemon (the host would, too)

launch() { # profile port [extension]
  "$CHROME" --headless=new --user-data-dir="$1" --remote-debugging-port="$2" \
    --load-extension="${3:-$EXT}" --disable-extensions-except="${3:-$EXT}" \
    --no-first-run --no-default-browser-check --disable-gpu --password-store=basic \
    ${CHROME_FLAGS---no-sandbox} about:blank >"$T/chrome-$2.log" 2>&1 &
  PIDS+=($!)
}
launch "$T/profile" "$CDP_PORT"
launch "$T/profile2" "$NOHOST_CDP_PORT"
launch "$T/profile3" "$COOKIE_CDP_PORT" "$T/ext-cookies"

export EXT_ID RANGE_PORT CDP_PORT NOHOST_CDP_PORT COOKIE_CDP_PORT SHOTS_DIR
export NDM_DL=$T/ndm-dl BROWSER_DL=$T/browser-dl
rc=0
"$NODE" scripts/e2e/browser-ext.mjs || rc=$?
if [ "$rc" != 0 ]; then for f in "$T"/chrome-*.log; do tail -n 20 "$f" >&2 || true; done; fi
exit $rc
