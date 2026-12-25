// Finding videos on pages, only when the person turned it on: it watches which
// addresses a tab asks for, and never blocks or changes a request. What it finds
// is kept per tab in session storage (memory only, gone with the browser).

import { api } from "./host.js";
import { dropLostCookieSites } from "./store.js";
import { addVideo, isClosed, samePage, sameSite, videoKind, videoName } from "./videos.js";

export const WATCH = { permissions: ["webRequest"], origins: ["http://*/*", "https://*/*"] };
const PREFIX = "videos:";
const COUNT_COLOR = "#18181a";

const keyOf = (tabId) => `${PREFIX}${tabId}`;

/** On, and the browser still allows it. */
export async function isFinding() {
  const { findVideos } = await api.storage.local.get("findVideos");
  return findVideos === true && (await api.permissions.contains(WATCH));
}

/** Call from a click: the browser asks the person. Nothing may be awaited before. */
export function turnFindingOn() {
  const asked = api.permissions.request(WATCH);
  // Saved at once: the browser's question may close the popup that asked.
  api.storage.local.set({ findVideos: true });
  return asked.then(async (ok) => {
    if (!ok) await api.storage.local.set({ findVideos: false });
    return ok;
  });
}

/** Off again, and give the access back. Returns the cookie sites that went with it. */
export async function turnFindingOff() {
  await api.storage.local.set({ findVideos: false });
  await api.permissions.remove(WATCH).catch(() => {});
  return dropLostCookieSites();
}

/** What was found on the tab: `{page, videos}`, or null. */
export async function foundOn(tabId) {
  const key = keyOf(tabId);
  return (await api.storage.session.get(key))[key] ?? null;
}

// ---------------------------------------------------------------- background

/** One change at a time: requests come faster than storage answers. */
let last = Promise.resolve();
function inTurn(change) {
  last = last.then(change).catch((e) => console.warn("NDM: video list", e?.message));
  return last;
}

/** The count on the tab's button; a "!", "?" or "+" for everything goes first. */
async function paint(tabId) {
  const found = await foundOn(tabId);
  const count = found?.videos.length ?? 0;
  try {
    const everywhere = await api.action.getBadgeText({});
    if (count && !everywhere) {
      await api.action.setBadgeBackgroundColor({ tabId, color: COUNT_COLOR });
      await api.action.setBadgeText({ tabId, text: String(count) });
    } else {
      if (everywhere) {
        const color = await api.action.getBadgeBackgroundColor({});
        await api.action.setBadgeBackgroundColor({ tabId, color });
      }
      await api.action.setBadgeText({ tabId, text: null });
    }
  } catch {
    /* the tab is gone */
  }
}

async function listedTabs() {
  const all = await api.storage.session.get(null);
  return Object.keys(all)
    .filter((k) => k.startsWith(PREFIX))
    .map((k) => Number(k.slice(PREFIX.length)));
}

/** After the badge for everything changed. */
export function repaint() {
  return inTurn(async () => {
    for (const tabId of await listedTabs()) await paint(tabId);
  });
}

async function forget(tabId) {
  await api.storage.session.remove(keyOf(tabId));
  await paint(tabId);
}

export function forgetAll() {
  return inTurn(async () => {
    for (const tabId of await listedTabs()) await forget(tabId);
  });
}

export function onRequest(d) {
  if (d.tabId < 0) return undefined;
  // A new page: what was found on the one before is gone.
  const opening = d.type === "main_frame";
  if (!opening && !videoKind(d.url)) return undefined;
  return inTurn(async () => {
    if (opening) await forget(d.tabId);
    if (!(await isFinding())) return;
    if (opening) await api.storage.session.set({ [keyOf(d.tabId)]: { page: d.url, videos: [] } });
    if (!videoKind(d.url)) return;
    const tab = await api.tabs.get(d.tabId);
    const found = (await foundOn(d.tabId)) ?? { page: tab.url, videos: [] };
    const from = d.initiator ?? d.originUrl ?? d.documentUrl;
    if ([d.url, found.page, from].some((u) => u && isClosed(u))) return;
    const video = { url: d.url, kind: videoKind(d.url), name: videoName(d.url, tab.title) };
    // A frame of another site: mostly an ad, sometimes the player.
    video.elsewhere = d.frameId > 0 && Boolean(from) && !sameSite(from, found.page);
    found.videos = addVideo(found.videos, video);
    found.private = Boolean(tab.incognito);
    found.storeId = tab.cookieStoreId;
    await api.storage.session.set({ [keyOf(d.tabId)]: found });
    await paint(d.tabId);
  });
}

export function onTabUpdated(tabId, change) {
  if (!change.url) return undefined;
  return inTurn(async () => {
    const found = await foundOn(tabId);
    if (found && !samePage(found.page, change.url)) await forget(tabId);
  });
}

export function onTabGone(tabId) {
  return inTurn(() => api.storage.session.remove(keyOf(tabId)));
}

let listening = false;

/** `webRequest` is there only once the person allowed it. */
export function listen() {
  if (listening || !api.webRequest) return;
  listening = true;
  api.webRequest.onBeforeRequest.addListener(onRequest, { urls: WATCH.origins });
}

/** Wire it up. Must run as the background script starts, so no event is missed. */
export function startFinder() {
  listen();
  api.permissions.onAdded.addListener(listen);
  api.permissions.onRemoved.addListener(async () => {
    if (!(await isFinding())) forgetAll();
  });
  api.storage.onChanged.addListener((changes, area) => {
    if (area === "local" && changes.findVideos?.newValue === false) forgetAll();
  });
  api.tabs.onUpdated.addListener(onTabUpdated);
  api.tabs.onRemoved.addListener(onTabGone);
  api.tabs.onReplaced.addListener((_added, removed) => onTabGone(removed));
}
