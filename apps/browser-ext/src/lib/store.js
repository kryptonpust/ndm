// Settings, notes about downloads handed to NDM, and cookie access. Cookies are
// read only for the download's own site, only when the person allowed it, and are
// passed straight on: never stored, never logged.

import { api } from "./host.js";
import { freshNotes, hostOf, normalizeSettings, originPattern, pruneMap } from "./logic.js";

export async function getSettings() {
  const { settings } = await api.storage.local.get("settings");
  return normalizeSettings(settings);
}

export async function saveSettings(settings) {
  const clean = normalizeSettings(settings);
  await api.storage.local.set({ settings: clean });
  return clean;
}

/** id -> {pageUrl, host, name, at}: which downloads came from this extension (and from which page). */
export async function getJobNotes() {
  const { jobs } = await api.storage.local.get("jobs");
  if (!jobs || typeof jobs !== "object") return {};
  const fresh = freshNotes(jobs, Date.now());
  if (Object.keys(fresh).length < Object.keys(jobs).length) await api.storage.local.set({ jobs: fresh });
  return fresh;
}

export async function noteJob(id, note) {
  const jobs = await getJobNotes();
  jobs[id] = { ...note, at: Date.now() };
  await api.storage.local.set({ jobs: pruneMap(jobs, 100) });
}

export async function forgetJob(...ids) {
  const jobs = await getJobNotes();
  for (const id of ids) delete jobs[id];
  await api.storage.local.set({ jobs });
}

export async function getWatches() {
  const { watches } = await api.storage.local.get("watches");
  return (Array.isArray(watches) ? watches : []).filter((w) => w.until > Date.now());
}

export async function addWatch(w) {
  const rest = (await getWatches()).filter((x) => x.jobId !== w.jobId);
  await api.storage.local.set({ watches: [...rest, w] });
}

export async function dropWatch(jobId) {
  const rest = (await getWatches()).filter((x) => x.jobId !== jobId);
  await api.storage.local.set({ watches: rest });
}

export async function getProblem() {
  const { problem } = await api.storage.local.get("problem");
  return problem ?? null;
}

export async function setProblem(problem) {
  if (problem) await api.storage.local.set({ problem: { ...problem, at: Date.now() } });
  else await api.storage.local.remove("problem");
}

/** Questions waiting for the person. Those of private windows are only in memory. */
export async function getPending() {
  const { pending } = await api.storage.local.get("pending");
  const hidden = (await api.storage.session?.get("pending"))?.pending;
  return [hidden, pending].flatMap((list) => (Array.isArray(list) ? list : []));
}

export async function setPending(list) {
  const kept = list.slice(0, 50);
  await api.storage.local.set({ pending: kept.filter((p) => !p.private) });
  await api.storage.session?.set({ pending: kept.filter((p) => p.private) });
}

// ---------------------------------------------------------------- cookies

function cookiePermission(url) {
  const origin = originPattern(url);
  return origin ? { permissions: ["cookies"], origins: [origin] } : null;
}

// The sites allowed to share cookies are our own list: access to all sites (for
// finding videos) must not quietly allow cookies everywhere.

export async function getCookieSites() {
  const { cookieSites } = await api.storage.local.get("cookieSites");
  if (Array.isArray(cookieSites)) return cookieSites;
  // From before the list was kept: the sites the browser was told about.
  const { origins = [] } = (await api.permissions.getAll()) ?? {};
  const sites = origins.map((o) => o.replace(/^https?:\/\//, "").replace(/\/\*$/, ""));
  return setCookieSites(sites.filter((s) => s && !s.includes("*")));
}

async function setCookieSites(sites) {
  const clean = [...new Set(sites)];
  await api.storage.local.set({ cookieSites: clean });
  return clean;
}

export async function addCookieSite(site) {
  return setCookieSites([...(await getCookieSites()), site]);
}

export async function removeCookieSite(site) {
  await setCookieSites((await getCookieSites()).filter((s) => s !== site));
  await api.permissions.remove({ origins: siteOrigins(site) }).catch(() => {});
}

/** Off the list: sites the browser no longer allows. Returns them. */
export async function dropLostCookieSites() {
  const sites = await getCookieSites();
  const lost = [];
  for (const site of sites) {
    const origins = siteOrigins(site);
    const some = await Promise.all(origins.map((o) => api.permissions.contains({ origins: [o] })));
    if (!some.includes(true)) lost.push(site);
  }
  if (lost.length) await setCookieSites(sites.filter((s) => !lost.includes(s)));
  return lost;
}

export function siteOrigins(site) {
  return [`https://${site}/*`, `http://${site}/*`];
}

/** Has the person let NDM read the cookies of this URL's site? */
export async function hasCookieAccess(url) {
  const p = cookiePermission(url);
  if (!p || !(await getCookieSites()).includes(hostOf(url))) return false;
  try {
    return await api.permissions.contains(p);
  } catch {
    return false;
  }
}

/** Ask the browser (must run inside a click or key press). */
export async function requestCookieAccess(url) {
  const p = cookiePermission(url);
  if (!p) return false;
  if (!(await api.permissions.request(p))) return false;
  await addCookieSite(hostOf(url));
  return true;
}

/** Cookies for `url` if sharing is on and this site was allowed; otherwise none. */
export async function cookiesFor(url, settings, storeId) {
  if (!settings.sendCookies || !(await hasCookieAccess(url))) return [];
  try {
    // Firefox keeps each container's cookies apart.
    return await api.cookies.getAll(storeId ? { url, storeId } : { url });
  } catch {
    return [];
  }
}
