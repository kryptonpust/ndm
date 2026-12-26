import assert from "node:assert/strict";
import test from "node:test";

import {
  DEFAULTS,
  MB,
  applyEvent,
  barCells,
  buildAddMessage,
  canRefresh,
  classifyHostError,
  cookieSite,
  cookiesForUrl,
  decide,
  detailLine,
  figures,
  formatBytes,
  formatEta,
  isExcluded,
  matchRefresh,
  normalizeSettings,
  normalizeSite,
  originPattern,
  percent,
  problemLine,
  siteMatches,
  siteOf,
  stateLabel,
  toggleAction,
  toggleSite,
} from "../src/lib/logic.js";

const S = (over = {}) => normalizeSettings({ ...DEFAULTS, ...over });

test("threshold decisions", () => {
  const s = S();
  const url = "https://example.com/big.iso";
  assert.deepEqual(decide(s, { url, size: 5 * MB }), { action: "capture", reason: "large" });
  assert.equal(decide(s, { url, size: 5 * MB - 1 }).action, "leave");
  assert.equal(decide(s, { url, size: 700 * MB }).action, "capture");
  // size not known yet: wait, and when waiting is over leave it to the browser
  assert.equal(decide(s, { url, size: -1 }).action, "wait");
  assert.equal(decide(s, { url, size: 0, sizeFinal: true }).action, "leave");
  assert.equal(decide(s, { url, size: null, sizeFinal: true }).reason, "unknown-size");
  // custom threshold
  assert.equal(decide(S({ thresholdMb: 100 }), { url, size: 99 * MB }).action, "leave");
  assert.equal(decide(S({ thresholdMb: 0 }), { url, size: 1 }).action, "capture");
});

test("modes", () => {
  const url = "https://example.com/a.zip";
  assert.equal(decide(S({ mode: "always" }), { url, size: 10 }).action, "capture");
  assert.equal(decide(S({ mode: "always" }), { url, size: -1 }).action, "capture");
  assert.equal(decide(S({ mode: "never" }), { url, size: 10 * MB * 100 }).action, "leave");
  assert.equal(decide(S({ mode: "ask" }), { url, size: 50 * MB }).action, "ask");
  assert.equal(decide(S({ mode: "ask" }), { url, size: 1 * MB }).action, "leave");
});

test("only web links are ever handed over", () => {
  for (const url of ["blob:https://example.com/x", "data:text/plain,hi", "file:///etc/passwd", "ftp://example.com/x", "javascript:1", "", "nonsense"]) {
    assert.deepEqual(decide(S({ mode: "always" }), { url, size: 999 * MB }), { action: "leave", reason: "not-web" }, url);
  }
});

test("excluded sites cover subdomains but not lookalikes", () => {
  const s = S({ mode: "always", excludedSites: ["example.com"] });
  assert.equal(decide(s, { url: "https://example.com/a" }).reason, "excluded");
  assert.equal(decide(s, { url: "https://files.example.com/a" }).reason, "excluded");
  assert.equal(decide(s, { url: "https://notexample.com/a" }).action, "capture");
  assert.equal(decide(s, { url: "https://example.com.evil.org/a" }).action, "capture");
  // the page the link was on counts too (a CDN download started from an excluded page)
  assert.equal(decide(s, { url: "https://cdn.net/a", referrer: "https://www.example.com/page" }).reason, "excluded");
  assert.equal(isExcluded(s, { url: "https://cdn.net/a", referrer: "" }), false);
});

test("site names are normalised", () => {
  assert.equal(normalizeSite("  HTTPS://Www.Example.com:8080/path?q "), "www.example.com");
  assert.equal(normalizeSite("*.example.com"), "example.com");
  assert.equal(normalizeSite("example.com:443"), "example.com");
  assert.equal(normalizeSite("not a site"), "");
  assert.equal(normalizeSite(""), "");
  assert.equal(normalizeSite("-bad-"), "");
  assert.ok(siteMatches("a.b.example.com", "example.com"));
  assert.ok(!siteMatches("example.com", "a.example.com"));
});

test("settings from storage are repaired", () => {
  assert.deepEqual(normalizeSettings(undefined), DEFAULTS);
  const s = normalizeSettings({ mode: "bogus", thresholdMb: -3, excludedSites: ["A.com", "a.com", "", "http://b.org/x"], sendCookies: "yes" });
  assert.equal(s.mode, "large");
  assert.equal(s.thresholdMb, 5);
  assert.deepEqual(s.excludedSites, ["a.com", "b.org"]);
  assert.equal(s.sendCookies, false);
});

test("per-site switch", () => {
  let s = S();
  s = toggleSite(s, "files.example.com", false);
  assert.deepEqual(s.excludedSites, ["files.example.com"]);
  s = toggleSite(s, "files.example.com", true);
  assert.deepEqual(s.excludedSites, []);
  // switching a subdomain back on removes the parent entry that covered it
  s = toggleSite(S({ excludedSites: ["example.com"] }), "www.example.com", true);
  assert.deepEqual(s.excludedSites, []);
});

test("origin matching for the cookie permission", () => {
  assert.equal(originPattern("https://files.example.com:8443/a/b?c=1"), "https://files.example.com/*");
  assert.equal(originPattern("http://example.com/x"), "http://example.com/*");
  assert.equal(originPattern("file:///x"), null);
  assert.equal(originPattern("blob:https://example.com/uuid"), null);
  assert.equal(originPattern("nonsense"), null);
});

const cookie = (over) => ({ name: "n", value: "v", domain: "example.com", hostOnly: false, path: "/", secure: false, ...over });

test("only cookies of the download's own site are kept", () => {
  const url = "https://files.example.com/a.zip";
  const kept = cookiesForUrl(
    [
      cookie({ name: "parent", domain: ".example.com" }),
      cookie({ name: "exact", domain: "files.example.com", hostOnly: true }),
      cookie({ name: "other", domain: "evil.com" }),
      cookie({ name: "sibling", domain: "cdn.example.com", hostOnly: true }),
      cookie({ name: "tld", domain: ".com" }),
      cookie({ name: "lookalike", domain: "notexample.com" }),
    ],
    url,
  );
  assert.deepEqual(kept.map((c) => c.name), ["parent", "exact"]);
  assert.equal(kept[0].host_only, false);
  assert.equal(kept[1].host_only, true);
  // a secure cookie never travels to a plain http download
  assert.deepEqual(cookiesForUrl([cookie({ secure: true })], "http://example.com/x"), []);
  assert.equal(cookiesForUrl([cookie({ secure: true })], "https://example.com/x").length, 1);
});

test("the add message", () => {
  const msg = buildAddMessage(7, {
    url: "https://example.com/a.zip",
    referrer: "https://example.com/page",
    page_url: "https://example.com/page",
    filename: "a.zip",
    size: 12345,
    mime: "application/zip",
    user_agent: "UA/1",
    replaces: "job-1",
    force: true,
    cookies: [cookie({ name: "sid", value: "s" }), cookie({ name: "x", domain: "evil.com" })],
  });
  assert.deepEqual(msg, {
    id: 7,
    type: "add",
    url: "https://example.com/a.zip",
    filename: "a.zip",
    referrer: "https://example.com/page",
    user_agent: "UA/1",
    page_url: "https://example.com/page",
    mime: "application/zip",
    replaces: "job-1",
    size: 12345,
    force: true,
    cookies: [{ name: "sid", value: "s", domain: "example.com", host_only: false, path: "/", secure: false }],
  });
  // nothing optional: no empty fields, no cookies key
  assert.deepEqual(buildAddMessage(1, { url: "https://e.org/x", referrer: "", size: -1, cookies: [] }), { id: 1, type: "add", url: "https://e.org/x" });
});

test("host errors are told apart", () => {
  assert.equal(classifyHostError("Specified native messaging host not found."), "host_missing");
  assert.equal(classifyHostError("No such native application dev.ndm.native_host"), "host_missing");
  assert.equal(classifyHostError("Access to the specified native messaging host is forbidden."), "host_missing");
  assert.equal(classifyHostError("Native host has exited."), "host_exited");
  assert.equal(classifyHostError("something else"), "host_error");
});

test("a request for a new link finds the download the person starts", () => {
  const now = 1_000_000;
  const watches = [{ jobId: "j1", host: "cdn.example.com", pageHost: "www.example.com", until: now + 1000 }];
  assert.equal(matchRefresh(watches, { url: "https://cdn.example.com/f?sig=2", referrer: "" }, now)?.jobId, "j1");
  assert.equal(matchRefresh(watches, { url: "https://other.net/f", referrer: "https://www.example.com/page" }, now)?.jobId, "j1");
  assert.equal(matchRefresh(watches, { url: "https://other.net/f", referrer: "https://evil.org/" }, now), null);
  assert.equal(matchRefresh(watches, { url: "https://cdn.example.com/f", referrer: "" }, now + 2000), null, "expired");
});

test("numbers read the way the app writes them", () => {
  assert.equal(formatBytes(0), "0 B");
  assert.equal(formatBytes(1500), "1.50 KB");
  assert.equal(formatBytes(42_500_000_000), "42.5 GB");
  assert.equal(formatBytes(-1), "");
  assert.equal(formatEta(30), "30 s left");
  assert.equal(formatEta(125), "2 min left");
  assert.equal(formatEta(3 * 3600 + 20 * 60), "3 h 20 min left");
});

const row = (over) => ({ id: "j", name: "f.iso", host: "example.com", state: "downloading", bytes_done: 1_000_000, total: 4_000_000, speed_bps: 500_000, bar: [], live: [], ...over });

test("rows say what is happening in words", () => {
  assert.equal(percent(row()), 25);
  assert.equal(percent(row({ total: null })), null);
  assert.equal(percent(row({ state: "done" })), 100);
  assert.equal(figures(row()), "1.00 MB of 4.00 MB · 500 KB/s · 6 s left");
  assert.equal(figures(row({ state: "done", bytes_done: 4_000_000 })), "4.00 MB");
  assert.equal(stateLabel(row({ state: "waiting", detail: "disk_space" })), "Waiting for disk space");
  assert.equal(detailLine(row({ state: "waiting", detail: "disk_space" })), "Free some space and NDM carries on.");
  const expired = row({ state: "failed", fail_class: "needs_input", detail: "403" });
  assert.equal(stateLabel(expired), "The link no longer works");
  assert.match(detailLine(expired), /expired/);
  assert.equal(toggleAction(row()), "pause");
  assert.equal(toggleAction(row({ state: "paused" })), "resume");
  assert.equal(toggleAction(row({ state: "done" })), null);
  assert.equal(toggleAction(expired), null, "an expired link is not resumed, it is replaced");
});

test("'open the page again' is offered only when there is a page to open", () => {
  const expired = row({ state: "failed", fail_class: "needs_input" });
  assert.equal(canRefresh(expired, { pageUrl: "https://example.com/page" }), true);
  assert.equal(canRefresh(expired, { pageUrl: null }), false);
  assert.equal(canRefresh(expired, undefined), false);
  assert.equal(canRefresh(expired, { pageUrl: "javascript:alert(1)" }), false);
  assert.equal(canRefresh(row(), { pageUrl: "https://example.com/page" }), false);
  assert.equal(canRefresh(row({ state: "failed", fail_class: "permanent" }), { pageUrl: "https://example.com/p" }), false);
});

test("the segmented bar", () => {
  const cells = barCells(row({ bar: [100, 100, 50, 0, 0], live: [2, 3] }));
  assert.deepEqual(cells.map((c) => c.kind), ["done", "done", "live", "live", "empty"]);
  assert.deepEqual(barCells({}), []);
});

test("pushed rows merge into the list, newest first, removed ones drop out", () => {
  let rows = applyEvent([], { jobs: [row({ id: "a", created_at_ms: 1 }), row({ id: "b", created_at_ms: 2 })] });
  assert.deepEqual(rows.map((r) => r.id), ["b", "a"]);
  rows = applyEvent(rows, { jobs: [row({ id: "a", created_at_ms: 1, state: "done" })], removed: ["b"] });
  assert.deepEqual(rows.map((r) => [r.id, r.state]), [["a", "done"]]);
});

test("a refused download says why, and offers cookies only where they may help", () => {
  assert.equal(
    problemLine({ message: "The site asks for a login that NDM does not have." }),
    "NDM couldn't take the last download (The site asks for a login that NDM does not have). The browser kept it.",
  );
  const site = siteOf("https://user:pw@files.example.com:8443/a/b.zip?sig=secret");
  assert.equal(site, "https://files.example.com:8443/");
  assert.equal(siteOf("blob:https://example.com/1"), null);
  assert.equal(cookieSite({ code: "needs_login", site }), site);
  assert.equal(cookieSite({ code: "not_the_same_file", site }), site);
  assert.equal(cookieSite({ code: "daemon_unavailable", site }), null);
  assert.equal(cookieSite({ code: "needs_login", site: null }), null);
});

test("the browser's name for NDM", async () => {
  const { browserKey } = await import("../src/lib/logic.js");
  const of = (...brands) => browserKey({ userAgentData: { brands: brands.map((brand) => ({ brand })) }, userAgent: "" });
  assert.equal(of("Chromium", "Google Chrome", "Not;A Brand"), "chrome");
  assert.equal(of("Chromium", "Microsoft Edge", "Not;A Brand"), "edge");
  assert.equal(of("Brave", "Chromium", "Not;A Brand"), "brave");
  assert.equal(of("Chromium", "Not;A Brand"), "chromium");
  assert.equal(of("Chromium", "Opera", "Not;A Brand"), null);
  assert.equal(browserKey({ userAgent: "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0" }), "firefox");
  assert.equal(browserKey({}), null);
});
