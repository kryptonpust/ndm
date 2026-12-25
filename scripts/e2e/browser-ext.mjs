// End-to-end check of the browser extension in a real Chromium, driven over the
// DevTools protocol (Node >= 22, no dependencies). Started by browser-ext.sh,
// which prepares a private NDM_HOME, the range server, the unpacked extension and
// the native host manifest inside a throwaway browser profile.
//
//   node browser-ext.mjs  (environment: see browser-ext.sh)

import http from "node:http";
import { existsSync, readFileSync, readdirSync, statSync, writeFileSync, mkdirSync } from "node:fs";
import { join } from "node:path";

const env = (k) => {
  const v = process.env[k];
  if (!v) throw new Error(`missing ${k}`);
  return v;
};
const NDM_HOME = env("NDM_HOME");
const CDP_PORT = env("CDP_PORT");
const RANGE = `http://127.0.0.1:${env("RANGE_PORT")}`;
const EXT_ID = env("EXT_ID");
const DL_NDM = env("NDM_DL");
const DL_BROWSER = env("BROWSER_DL");
const SHOTS = process.env.SHOTS_DIR ?? "";
const NOHOST_PORT = process.env.NOHOST_CDP_PORT ?? "";
// A browser whose copy of the extension already has the cookie permission (see browser-ext.sh).
const COOKIE_PORT = process.env.COOKIE_CDP_PORT ?? "";

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
let failures = 0;
function ok(cond, what, extra = "") {
  console.log(`${cond ? "ok  " : "FAIL"} - ${what}${cond ? "" : ` ${extra}`}`);
  if (!cond) failures += 1;
}
async function until(what, secs, f) {
  const end = Date.now() + secs * 1000;
  for (;;) {
    const v = await f();
    if (v) return v;
    if (Date.now() > end) {
      ok(false, `timed out waiting for ${what}`);
      throw new Error(`timeout: ${what}`);
    }
    await sleep(200);
  }
}

// ------------------------------------------------------------ CDP

class Cdp {
  constructor(url) {
    this.n = 0;
    this.waiting = new Map();
    this.ws = new WebSocket(url);
    this.ready = new Promise((res, rej) => {
      this.ws.addEventListener("open", res);
      this.ws.addEventListener("error", rej);
    });
    this.ws.addEventListener("message", (e) => {
      const m = JSON.parse(e.data);
      const w = this.waiting.get(m.id);
      if (w) {
        this.waiting.delete(m.id);
        if (m.error) w.reject(new Error(`${w.method}: ${m.error.message}`));
        else w.resolve(m.result);
      }
    });
  }
  send(method, params = {}, sessionId) {
    const id = ++this.n;
    this.ws.send(JSON.stringify({ id, method, params, sessionId }));
    return new Promise((resolve, reject) => this.waiting.set(id, { resolve, reject, method }));
  }
  async attach(targetId) {
    const { sessionId } = await this.send("Target.attachToTarget", { targetId, flatten: true });
    return {
      send: (m, p) => this.send(m, p, sessionId),
      eval: async (expression) => {
        const r = await this.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true }, sessionId);
        if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text);
        return r.result.value;
      },
    };
  }
  targets() {
    return this.send("Target.getTargets").then((r) => r.targetInfos);
  }
}

async function connect(port) {
  const info = await until("the browser's debugging port", 30, async () => {
    try {
      return await (await fetch(`http://127.0.0.1:${port}/json/version`)).json();
    } catch {
      return null;
    }
  });
  const cdp = new Cdp(info.webSocketDebuggerUrl);
  await cdp.ready;
  return cdp;
}

// ------------------------------------------------------------ NDM daemon (as the UI would)

function daemon(method, path, body) {
  const token = readFileSync(join(NDM_HOME, "bootstrap-token"), "utf8").trim();
  return new Promise((resolve, reject) => {
    const req = http.request(
      { socketPath: join(NDM_HOME, "run", "ndm.sock"), path, method, headers: { authorization: `Bearer ${token}`, "content-type": "application/json" } },
      (res) => {
        let data = "";
        res.on("data", (c) => (data += c));
        res.on("end", () => resolve(data ? JSON.parse(data) : null));
      },
    );
    req.on("error", reject);
    if (body) req.write(JSON.stringify(body));
    req.end();
  });
}
const jobs = async () => (await daemon("GET", "/jobs")).jobs;
const jobFor = async (needle) => (await jobs()).find((j) => JSON.stringify(j.request.source).includes(needle));

// ------------------------------------------------------------ a page that links to a download (for the referrer)

const pageServer = http.createServer((req, res) => {
  res.setHeader("content-type", "text/html");
  // Signing in: cookies ignore ports, so this one goes to the range server too.
  if (new URL(req.url, "http://x").searchParams.has("cookie")) res.setHeader("set-cookie", "session=ok; Path=/");
  const target = new URL(req.url, "http://x").searchParams.get("go") ?? "/";
  res.end(`<!doctype html><title>page</title><a id=go href="${RANGE}${target}">download</a>`);
});
await new Promise((r) => pageServer.listen(0, "127.0.0.1", r));
const PAGE = `http://127.0.0.1:${pageServer.address().port}`;

// ------------------------------------------------------------ run

const cdp = await connect(CDP_PORT);
mkdirSync(DL_BROWSER, { recursive: true });
await cdp.send("Browser.setDownloadBehavior", { behavior: "allow", downloadPath: DL_BROWSER, eventsEnabled: true });

const sw = await until("the extension's background worker", 30, async () => {
  const t = (await cdp.targets()).find((x) => x.type === "service_worker" && x.url.startsWith(`chrome-extension://${EXT_ID}/`));
  return t ? cdp.attach(t.targetId) : null;
});
ok(true, `the extension is loaded with the id ${EXT_ID}`);
const setSettings = (s) => sw.eval(`chrome.storage.local.set({settings: ${JSON.stringify(s)}})`);
const page = async (url) => {
  const { targetId } = await cdp.send("Target.createTarget", { url: "about:blank" });
  const p = await cdp.attach(targetId);
  await p.send("Page.enable");
  if (url) await p.send("Page.navigate", { url });
  return { p, targetId };
};

// The daemon takes new downloads into a folder we control.
{
  const s = await daemon("GET", "/settings");
  await daemon("PUT", "/settings", { ...s, default_download_dir: DL_NDM });
}

// hello through the real native host
{
  const r = await sw.eval(`chrome.runtime.sendNativeMessage("dev.ndm.native_host", {id: 1, type: "hello"})`);
  ok(r?.ok === true && r.protocol === 1 && r.daemon?.ok === true, "the browser starts the native host and it reaches the daemon", JSON.stringify(r));
}

// 1. a large download is taken over by NDM
await setSettings({ mode: "large", thresholdMb: 5 });
{
  const { targetId } = await page(`${RANGE}/big.bin?size=20000000`);
  const job = await until("NDM to take the big download", 40, async () => {
    const j = await jobFor("big.bin");
    return j && j.state.state === "done" ? j : null;
  });
  ok(true, "a large download reaches NDM and finishes there");
  const file = join(DL_NDM, "big.bin");
  ok(existsSync(file) && statSync(file).size === 20_000_000, "NDM saved the whole file", file);
  await sleep(1500);
  ok(!existsSync(join(DL_BROWSER, "big.bin")), "the browser's own copy is gone");
  const left = await sw.eval(`chrome.downloads.search({}).then(l => l.filter(d => d.url.includes("big.bin")).length)`);
  ok(left === 0, "the browser's download entry was removed", String(left));
  ok(job.request.headers.some(([k]) => k === "User-Agent"), "the browser's user agent went along");
  await cdp.send("Target.closeTarget", { targetId });
}

// 2. a small download stays with the browser
{
  const { targetId } = await page(`${RANGE}/small.bin?size=500000`);
  await until("the browser to save the small file", 30, () => existsSync(join(DL_BROWSER, "small.bin")) && statSync(join(DL_BROWSER, "small.bin")).size === 500_000);
  ok(true, "a small download is saved by the browser");
  ok(!(await jobFor("small.bin")), "and NDM never saw it");
  await cdp.send("Target.closeTarget", { targetId });
}

// 3. the per-site switch keeps a large download in the browser
await setSettings({ mode: "large", thresholdMb: 5, excludedSites: ["127.0.0.1"] });
{
  const { targetId } = await page(`${RANGE}/excluded.bin?size=7000000`);
  await until("the browser to save the excluded site's file", 40, () => existsSync(join(DL_BROWSER, "excluded.bin")) && statSync(join(DL_BROWSER, "excluded.bin")).size === 7_000_000);
  ok(true, "a download from an excluded site stays with the browser");
  ok(!(await jobFor("excluded.bin")), "and NDM never saw it");
  await cdp.send("Target.closeTarget", { targetId });
}

// 4. "never" mode
await setSettings({ mode: "never" });
{
  const { targetId } = await page(`${RANGE}/never.bin?size=7000000`);
  await until("the browser to save the file in 'never' mode", 40, () => existsSync(join(DL_BROWSER, "never.bin")) && statSync(join(DL_BROWSER, "never.bin")).size === 7_000_000);
  ok(!(await jobFor("never.bin")), "mode 'never' leaves every download to the browser");
  await cdp.send("Target.closeTarget", { targetId });
}

// 5. a link that expired: the popup offers a new one, and the next download from that page replaces it
await setSettings({ mode: "large", thresholdMb: 5 });
let failedId;
{
  const r = await sw.eval(`chrome.runtime.sendNativeMessage("dev.ndm.native_host", {id: 2, type: "add", url: "${RANGE}/old.bin?status=403", force: true})`);
  ok(r?.ok === true, "NDM takes a link that the server refuses", JSON.stringify(r));
  failedId = r.job.id;
  const j = await until("the link to fail as expired", 30, async () => {
    const x = (await jobs()).find((k) => k.id === failedId);
    return x && x.state.state === "failed" ? x : null;
  });
  ok(j.state.detail.class === "needs_input", "the failure is the 'needs a new link' kind", JSON.stringify(j.state));
  await sw.eval(`chrome.storage.local.set({jobs: {"${failedId}": {pageUrl: "${PAGE}/?go=/fresh.bin%3Fsize%3D12000000", host: "127.0.0.1", cookiesSent: 0, at: Date.now()}}})`);
}
{
  const { targetId, p } = await page(`chrome-extension://${EXT_ID}/popup/popup.html`);
  await p.send("Emulation.setDeviceMetricsOverride", { width: 380, height: 640, deviceScaleFactor: 2, mobile: false });
  const text = await until("the popup to list the downloads", 30, async () => {
    const t = await p.eval(`document.body.innerText`);
    return t.includes("old.bin") && t.includes("big.bin") ? t : null;
  });
  ok(text.includes("The link no longer works") && text.includes("Open the page again to get a new link"), "the popup lists downloads and offers 'Open the page again to get a new link'");
  ok(text.includes("big.bin") && /20\.0 MB/.test(text), "the popup shows the finished download with its size");
  const a11y = await p.eval(`(() => {
    const bars = [...document.querySelectorAll('[role=progressbar]')];
    return { bars: bars.length, labelled: bars.every(b => b.getAttribute('aria-label')), buttons: [...document.querySelectorAll('button')].every(b => b.textContent.trim().length > 0), h1: document.querySelectorAll('h1').length, lang: document.documentElement.lang };
  })()`);
  ok(a11y.bars >= 2 && a11y.labelled && a11y.buttons && a11y.h1 === 1 && a11y.lang === "en", "the popup's progress bars and buttons are labelled", JSON.stringify(a11y));
  if (SHOTS) {
    mkdirSync(SHOTS, { recursive: true });
    for (const scheme of ["light", "dark"]) {
      await p.send("Emulation.setEmulatedMedia", { features: [{ name: "prefers-color-scheme", value: scheme }] });
      await sleep(300);
      const h = await p.eval(`document.documentElement.scrollHeight`);
      const shot = await p.send("Page.captureScreenshot", { format: "png", clip: { x: 0, y: 0, width: 380, height: Math.min(h, 800), scale: 1 } });
      writeFileSync(join(SHOTS, `popup-${scheme}.png`), Buffer.from(shot.data, "base64"));
    }
  }
  // click the refresh button: the page opens in a new tab
  const before = (await cdp.targets()).filter((t) => t.type === "page").length;
  await p.eval(`[...document.querySelectorAll('button')].find(b => b.textContent.includes('Open the page again')).click()`);
  const opened = await until("the page to open again", 20, async () => (await cdp.targets()).find((t) => t.type === "page" && t.url.startsWith(PAGE)));
  ok(opened && (await cdp.targets()).filter((t) => t.type === "page").length > before, "'Open the page again' opens the page the download came from");
  // the person starts the download on that page
  const pg = await cdp.attach(opened.targetId);
  await sleep(500);
  await pg.eval(`document.getElementById('go').click()`);
  const fresh = await until("the new link to arrive and finish", 40, async () => {
    const j = await jobFor("fresh.bin");
    return j && j.state.state === "done" ? j : null;
  });
  ok(fresh && !(await jobs()).some((j) => j.id === failedId), "the new link replaces the expired download in NDM's list");
  ok(statSync(join(DL_NDM, "fresh.bin")).size === 12_000_000, "and the file is complete");
  await cdp.send("Target.closeTarget", { targetId: opened.targetId });
  await cdp.send("Target.closeTarget", { targetId });
}

// 6. options page renders and saves
{
  const { targetId, p } = await page(`chrome-extension://${EXT_ID}/options/options.html`);
  await until("the options page", 20, async () => (await p.eval(`document.querySelector('input[name=mode]:checked')?.value`)) === "large");
  await p.eval(`(() => { const t = document.getElementById('threshold'); t.value = '64'; t.dispatchEvent(new Event('change')); })()`);
  await sleep(500);
  const saved = await sw.eval(`chrome.storage.local.get('settings').then(r => r.settings.thresholdMb)`);
  ok(saved === 64, "the options page saves the size threshold", String(saved));
  if (SHOTS) {
    await p.send("Emulation.setDeviceMetricsOverride", { width: 760, height: 900, deviceScaleFactor: 1, mobile: false });
    const shot = await p.send("Page.captureScreenshot", { format: "png" });
    writeFileSync(join(SHOTS, "options-light.png"), Buffer.from(shot.data, "base64"));
  }
  await cdp.send("Target.closeTarget", { targetId });
}

// Sign in on the page, then start the download there.
const signedInDownload = async (on, name, gate) => {
  const go = encodeURIComponent(`/${name}?size=20000000&gate=${gate}`);
  const { targetId } = await on.send("Target.createTarget", { url: `${PAGE}/?cookie=1&go=${go}` });
  const p = await on.attach(targetId);
  await until("the signed-in page", 20, () => p.eval(`Boolean(document.getElementById('go'))`).catch(() => false));
  await p.eval(`document.getElementById('go').click()`);
  return targetId;
};
const within = async (secs, f) => {
  for (const end = Date.now() + secs * 1000; Date.now() < end; await sleep(200)) {
    if (await f()) return true;
  }
  return false;
};
const wholeFile = (path) => existsSync(path) && statSync(path).size === 20_000_000;

// 7. a file behind a login, cookies not shared: the browser keeps its copy
await setSettings({ mode: "large", thresholdMb: 5 });
for (const [gate, why] of [
  ["page", "The site gave NDM a different file from the one your browser is getting"],
  ["403", "The site asks for a login that NDM does not have"],
]) {
  const name = `locked-${gate}.bin`;
  await sw.eval(`chrome.storage.local.remove('problem')`);
  const targetId = await signedInDownload(cdp, name, gate);
  ok(await within(40, () => wholeFile(join(DL_BROWSER, name))), `${gate}: the browser finishes its own copy, whole`);
  ok(!(await jobFor(name)), `${gate}: NDM keeps no download of it`);
  const left = readdirSync(DL_NDM).filter((f) => f.startsWith(`locked-${gate}`));
  ok(left.length === 0, `${gate}: nothing is left in NDM's folder`, left.join(", "));
  const stored = await sw.eval(`chrome.storage.local.get('problem').then(r => JSON.stringify(r.problem ?? null))`);
  ok(!/session|gate=|size=/.test(stored), `${gate}: what is stored about it has no cookie and no query`, stored);
  await cdp.send("Target.closeTarget", { targetId });
  const popup = await page(`chrome-extension://${EXT_ID}/popup/popup.html`);
  await sleep(2000); // news from NDM arrives after the list: the line must survive it
  const text = await popup.p.eval(`document.body.innerText`);
  ok(text.includes(why) && text.includes("The browser kept it"), `${gate}: the popup says why`, text);
  ok(text.includes("Share this site's cookies with NDM"), `${gate}: and offers to share the site's cookies`);
  await cdp.send("Target.closeTarget", { targetId: popup.targetId });
}

// 8. the same with cookie sharing allowed: NDM takes over as usual
if (COOKIE_PORT) {
  const other = await connect(COOKIE_PORT);
  await other.send("Browser.setDownloadBehavior", { behavior: "allow", downloadPath: `${DL_BROWSER}-cookies`, eventsEnabled: true });
  const worker = await until("the second extension's worker", 30, async () => {
    const t = (await other.targets()).find((x) => x.type === "service_worker" && x.url.startsWith(`chrome-extension://${EXT_ID}/`));
    return t ? other.attach(t.targetId) : null;
  });
  await worker.eval(`chrome.storage.local.set({settings: {mode: "large", thresholdMb: 5, sendCookies: true}})`);
  const targetId = await signedInDownload(other, "shared.bin", "page");
  ok(await within(40, async () => (await jobFor("shared.bin"))?.state.state === "done"), "with the site's cookies NDM takes the download");
  ok(wholeFile(join(DL_NDM, "shared.bin")), "and saves the whole file");
  await sleep(1500);
  ok(!existsSync(join(`${DL_BROWSER}-cookies`, "shared.bin")), "the browser's own copy is gone");
  await other.send("Target.closeTarget", { targetId });
}

// 9. a browser where the host is not installed shows one clear line
if (NOHOST_PORT) {
  const other = await connect(NOHOST_PORT);
  const { targetId, p } = await (async () => {
    const { targetId } = await other.send("Target.createTarget", { url: `chrome-extension://${EXT_ID}/popup/popup.html` });
    return { targetId, p: await other.attach(targetId) };
  })();
  const t = await until("the setup line", 20, async () => {
    const x = await p.eval(`(document.getElementById('setup')?.hidden === false) ? document.getElementById('setup').innerText : ''`);
    return x || null;
  });
  ok(/isn't connected to this browser/.test(t) && t.includes("ndm native-host install"), "without the host the popup says so and shows the install command", t);
  if (SHOTS) {
    await p.send("Emulation.setDeviceMetricsOverride", { width: 380, height: 300, deviceScaleFactor: 2, mobile: false });
    const shot = await p.send("Page.captureScreenshot", { format: "png" });
    writeFileSync(join(SHOTS, "popup-no-host.png"), Buffer.from(shot.data, "base64"));
  }
  await other.send("Target.closeTarget", { targetId });
}

console.log(failures ? `${failures} check(s) failed` : "all checks passed");
pageServer.close();
process.exit(failures ? 1 : 0);
