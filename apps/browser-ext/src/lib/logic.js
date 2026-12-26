// Pure logic of the NDM extension: no browser APIs in here, so Node can test it.

export const HOST_NAME = "dev.ndm.native_host";
export const PROTOCOL = 1;
export const MB = 1024 * 1024;

export const DEFAULTS = Object.freeze({
  // "large": only downloads of at least `thresholdMb`; "always"; "ask" (large ones, you decide); "never".
  mode: "large",
  thresholdMb: 5,
  // Host names (and everything under them) whose downloads the browser keeps.
  excludedSites: [],
  // Whether the cookies of the download's own site may go along. Each site
  // still needs its own permission from the browser.
  sendCookies: false,
});

export const MODES = ["large", "always", "ask", "never"];

/** Settings from storage (anything may be missing or wrong) as a complete, valid object. */
export function normalizeSettings(raw) {
  const r = raw && typeof raw === "object" ? raw : {};
  const mb = Number(r.thresholdMb);
  return {
    mode: MODES.includes(r.mode) ? r.mode : DEFAULTS.mode,
    thresholdMb: Number.isFinite(mb) && mb >= 0 && mb <= 1024 * 1024 ? mb : DEFAULTS.thresholdMb,
    excludedSites: Array.isArray(r.excludedSites)
      ? [...new Set(r.excludedSites.map(normalizeSite).filter(Boolean))]
      : [],
    sendCookies: r.sendCookies === true,
  };
}

/** `https://Www.Example.com:8080/x` -> `www.example.com`; junk -> "". */
export function normalizeSite(text) {
  let s = String(text ?? "").trim().toLowerCase();
  if (!s) return "";
  if (s.includes("://")) {
    try {
      s = new URL(s).hostname;
    } catch {
      return "";
    }
  }
  s = s.replace(/^\*\./, "").replace(/^\./, "");
  s = s.replace(/[/?#].*$/, "").replace(/:\d+$/, "");
  return /^[a-z0-9]([a-z0-9.-]*[a-z0-9])?$/.test(s) || /^\[[0-9a-f:]+\]$/.test(s) ? s : "";
}

export function isHttp(url) {
  try {
    const u = new URL(url);
    return u.protocol === "http:" || u.protocol === "https:";
  } catch {
    return false;
  }
}

export function hostOf(url) {
  try {
    return new URL(url).hostname.toLowerCase();
  } catch {
    return "";
  }
}

/** `example.com` covers example.com and www.example.com, not notexample.com. */
export function siteMatches(host, site) {
  const h = String(host ?? "").toLowerCase();
  const s = normalizeSite(site);
  if (!h || !s) return false;
  return h === s || h.endsWith("." + s);
}

export function isExcluded(settings, { url, referrer }) {
  const hosts = [hostOf(url), hostOf(referrer)].filter(Boolean);
  return settings.excludedSites.some((site) => hosts.some((h) => siteMatches(h, site)));
}

/** The settings after the per-site switch: `capture` false keeps `host` with the browser. */
export function toggleSite(settings, host, capture) {
  const h = normalizeSite(host);
  const rest = settings.excludedSites.filter((site) => !siteMatches(h, site));
  return { ...settings, excludedSites: capture || !h ? rest : [...rest, h] };
}

/**
 * What to do with a download the browser has started.
 * `size` is the byte count the browser knows (0, -1 or null when it does not);
 * `sizeFinal` says there is no point waiting for it any longer.
 * Returns {action: "capture" | "ask" | "wait" | "leave", reason}.
 */
export function decide(settings, d) {
  if (!isHttp(d.url)) return { action: "leave", reason: "not-web" };
  if (settings.mode === "never") return { action: "leave", reason: "off" };
  if (isExcluded(settings, d)) return { action: "leave", reason: "excluded" };
  if (settings.mode === "always") return { action: "capture", reason: "always" };
  const size = Number(d.size);
  if (!(size > 0)) {
    return d.sizeFinal ? { action: "leave", reason: "unknown-size" } : { action: "wait", reason: "unknown-size" };
  }
  if (size < settings.thresholdMb * MB) return { action: "leave", reason: "small" };
  return { action: settings.mode === "ask" ? "ask" : "capture", reason: "large" };
}

/** Pattern for `permissions.request({origins})`: just the download's own origin. */
export function originPattern(url) {
  try {
    const u = new URL(url);
    if (u.protocol !== "http:" && u.protocol !== "https:") return null;
    return `${u.protocol}//${u.hostname.includes(":") ? `[${u.hostname.replace(/[[\]]/g, "")}]` : u.hostname}/*`;
  } catch {
    return null;
  }
}

function domainMatches(host, domain) {
  const d = String(domain ?? "").replace(/^\./, "").toLowerCase();
  if (!d) return false;
  return host === d || (host.endsWith("." + d) && d.includes("."));
}

/**
 * Cookies as the host wants them, keeping only those that belong to `url`
 * (the host checks again; this is the first lock, not the only one).
 */
export function cookiesForUrl(cookies, url) {
  const host = hostOf(url);
  if (!host || !Array.isArray(cookies)) return [];
  let secureOk = false;
  try {
    secureOk = new URL(url).protocol === "https:";
  } catch {
    return [];
  }
  return cookies
    .filter((c) => c && typeof c.name === "string" && typeof c.value === "string")
    .filter((c) => (c.hostOnly ? String(c.domain).toLowerCase() === host : domainMatches(host, c.domain)))
    .filter((c) => !c.secure || secureOk)
    .map((c) => ({
      name: c.name,
      value: c.value,
      domain: c.domain,
      host_only: Boolean(c.hostOnly),
      path: c.path,
      secure: Boolean(c.secure),
    }));
}

/** The "add" message. `cookies` are chrome.cookies objects; only those of the download's own site are kept. */
export function buildAddMessage(id, d) {
  const msg = { id, type: "add", url: d.url };
  for (const key of ["filename", "referrer", "user_agent", "page_url", "mime", "replaces", "name"]) {
    if (typeof d[key] === "string" && d[key] !== "") msg[key] = d[key];
  }
  if (Number(d.size) > 0) msg.size = Number(d.size);
  if (d.force) msg.force = true;
  if (Array.isArray(d.cookies) && d.cookies.length) {
    const kept = cookiesForUrl(d.cookies, d.url); // raw chrome.cookies objects in
    if (kept.length) msg.cookies = kept;
  }
  return msg;
}

/** What went wrong when the native host could not be reached (browser error text -> code). */
export function classifyHostError(text) {
  const t = String(text ?? "").toLowerCase();
  if (/not found|no such native application|not installed|forbidden|access to the specified native messaging host/.test(t)) {
    return "host_missing";
  }
  if (/exited|disconnected|terminated|closed/.test(t)) return "host_exited";
  return "host_error";
}

export function installCommand() {
  return "ndm native-host install";
}

/** Refusals that sharing the site's cookies may cure. */
const LOGIN_CODES = ["needs_login", "not_the_same_file"];

/** The popup's line about the last download NDM did not take. */
export function problemLine(problem) {
  const why = String(problem.message ?? "").replace(/[.\s]+$/, "");
  return `NDM couldn't take the last download (${why}). The browser kept it.`;
}

/** The site whose cookies to offer to share for this problem, or null. */
export function cookieSite(problem) {
  return LOGIN_CODES.includes(problem?.code) && isHttp(problem.site) ? problem.site : null;
}

/** Just the site of a link: no path, query or login in it. */
export function siteOf(url) {
  return isHttp(url) ? `${new URL(url).origin}/` : null;
}

/** Match a "get a new link" request to a download the browser just started. */
export function matchRefresh(watches, d, now) {
  const host = hostOf(d.url);
  const page = hostOf(d.referrer);
  return (
    (watches ?? []).find(
      (w) => w.until > now && (siteMatches(host, w.host) || (page && siteMatches(page, w.pageHost ?? w.host))),
    ) ?? null
  );
}

/** Keep the newest `max` entries of an id -> {at} map. */
export function pruneMap(map, max) {
  const entries = Object.entries(map ?? {}).sort((a, b) => (b[1].at ?? 0) - (a[1].at ?? 0));
  return Object.fromEntries(entries.slice(0, max));
}

/** A note about a download is kept this long at most. */
export const NOTE_DAYS = 30;

/** The notes that are not too old. */
export function freshNotes(notes, now) {
  const since = now - NOTE_DAYS * 24 * 60 * 60 * 1000;
  return Object.fromEntries(Object.entries(notes ?? {}).filter(([, n]) => (n?.at ?? 0) > since));
}

/** Ids of notes whose download NDM no longer has. Only a list of everything can tell. */
export function goneNotes(notes, reply) {
  if (!Array.isArray(reply?.jobs) || reply.jobs.length !== reply.total) return [];
  const there = new Set(reply.jobs.map((j) => j.id));
  return Object.keys(notes ?? {}).filter((id) => !there.has(id));
}

/** The browser has doubts about this file: it stays where the browser can warn about it. */
export function isDangerous(item) {
  return Boolean(item?.danger) && item.danger !== "safe" && item.danger !== "accepted";
}

// ---------------------------------------------------------------- display

const UNITS = ["B", "KB", "MB", "GB", "TB"];

export function formatBytes(n) {
  if (!Number.isFinite(n) || n < 0) return "";
  let v = n;
  let u = 0;
  while (v >= 1000 && u < UNITS.length - 1) {
    v /= 1000;
    u += 1;
  }
  const digits = u === 0 || v >= 100 ? 0 : v >= 10 ? 1 : 2;
  return `${v.toFixed(digits)} ${UNITS[u]}`;
}

export function formatSpeed(bps) {
  return bps > 0 ? `${formatBytes(bps)}/s` : "";
}

export function formatEta(secs) {
  if (!Number.isFinite(secs) || secs < 0) return "";
  if (secs < 60) return `${Math.max(1, Math.round(secs))} s left`;
  if (secs < 3600) return `${Math.round(secs / 60)} min left`;
  const h = Math.floor(secs / 3600);
  const m = Math.round((secs % 3600) / 60);
  return m ? `${h} h ${m} min left` : `${h} h left`;
}

/** State in words (colour is never the only sign). */
export function stateLabel(row) {
  switch (row.state) {
    case "queued":
      return "Waiting to start";
    case "resolving":
      return "Checking the link";
    case "downloading":
      return "Downloading";
    case "verifying":
      return "Checking the file";
    case "finishing":
      return "Saving the file";
    case "done":
      return "Done";
    case "paused":
      return "Paused";
    case "cancelled":
      return "Cancelled";
    case "waiting":
      return row.detail === "disk_space" ? "Waiting for disk space" : "Waiting";
    case "failed":
      return row.fail_class === "needs_input" ? "The link no longer works" : "Failed";
    default:
      return "";
  }
}

export function percent(row) {
  if (row.state === "done") return 100;
  if (!(row.total > 0)) return null;
  return Math.min(100, Math.floor((row.bytes_done / row.total) * 100));
}

/** The numbers line: "12.3 MB of 40.0 MB · 3.2 MB/s · 2 min left". */
export function figures(row) {
  const parts = [];
  if (row.total > 0) {
    parts.push(row.state === "done" ? formatBytes(row.total) : `${formatBytes(row.bytes_done)} of ${formatBytes(row.total)}`);
  } else if (row.bytes_done > 0) {
    parts.push(formatBytes(row.bytes_done));
  }
  if (row.state === "downloading") {
    const speed = formatSpeed(row.speed_bps);
    if (speed) parts.push(speed);
    if (row.speed_bps > 0 && row.total > 0) parts.push(formatEta((row.total - row.bytes_done) / row.speed_bps));
  }
  return parts.join(" · ");
}

/** Second line under the name: where from, and what is wrong when something is. */
export function detailLine(row) {
  if (row.state === "failed") {
    if (row.fail_class === "needs_input") return "The site no longer accepts this link, often because it expired.";
    return row.detail ? String(row.detail) : "";
  }
  if (row.state === "waiting" && row.detail === "disk_space") return "Free some space and NDM carries on.";
  return "";
}

/** Whether to offer "Open the page again to get a new link". */
export function canRefresh(row, origin) {
  return row.state === "failed" && row.fail_class === "needs_input" && Boolean(origin?.pageUrl) && isHttp(origin.pageUrl);
}

/** What the pause/resume button does for a row, or null. */
export function toggleAction(row) {
  if (["downloading", "resolving", "queued", "waiting"].includes(row.state)) return "pause";
  if (["paused", "cancelled"].includes(row.state) || (row.state === "failed" && row.fail_class !== "needs_input")) return "resume";
  return null;
}

/**
 * Cells of the segmented bar: each {kind: "done" | "live" | "empty"} (shape
 * and position carry the meaning too, not colour alone: done cells are full
 * height, in-flight ones half height, empty ones a thin line).
 */
export function barCells(row) {
  const cells = Array.isArray(row.bar) ? row.bar : [];
  const live = new Set(Array.isArray(row.live) ? row.live : []);
  return cells.map((pct, i) => {
    if (pct >= 100) return { kind: "done", pct: 100 };
    if (live.has(i)) return { kind: "live", pct };
    return pct > 0 ? { kind: "live", pct } : { kind: "empty", pct: 0 };
  });
}

/** Newest download first; rows keep their place while their state changes. */
export function sortRows(rows) {
  return [...rows].sort((a, b) => (b.created_at_ms ?? 0) - (a.created_at_ms ?? 0));
}

/** Merge pushed rows into the list and drop removed ids. */
export function applyEvent(rows, ev) {
  const byId = new Map(rows.map((r) => [r.id, r]));
  for (const r of ev.jobs ?? []) byId.set(r.id, r);
  for (const id of ev.removed ?? []) byId.delete(id);
  return sortRows([...byId.values()]);
}

/** Which browser this is, as NDM calls them (its Settings show each one's state); null when unsure. */
export function browserKey(nav = globalThis.navigator) {
  const brands = (nav?.userAgentData?.brands ?? []).map((b) => b.brand);
  if (brands.includes("Microsoft Edge")) return "edge";
  if (brands.includes("Brave")) return "brave";
  if (brands.includes("Google Chrome")) return "chrome";
  if (brands.length === 0) return /\bFirefox\//.test(nav?.userAgent ?? "") ? "firefox" : null;
  // Opera, Vivaldi and others name themselves beside Chromium; the third brand is a made-up one.
  return brands.includes("Chromium") && brands.length === 2 ? "chromium" : null;
}
