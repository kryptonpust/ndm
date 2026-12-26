// Background script (service worker in Chromium, event page in Firefox).
// Captures downloads and hands them to NDM through the native messaging host.

import { foundOn, listen, repaint, startFinder } from "./lib/finder.js";
import { api, HostError, sayHere, sendOnce } from "./lib/host.js";
import { buildAddMessage, decide, isDangerous, isHttp, matchRefresh, hostOf, siteOf } from "./lib/logic.js";
import {
  cookiesFor,
  dropWatch,
  getCookieSites,
  getJobNotes,
  getPending,
  getSettings,
  getWatches,
  noteJob,
  setPending,
  setProblem,
} from "./lib/store.js";
import { mainVideo, videoName } from "./lib/videos.js";

const MENU_ID = "ndm-download";
/** Downloads this script is already dealing with. */
const busy = new Set();
/** Waiters for "the browser now knows the size". */
const sizeWaiters = new Map();

const WAIT_FOR_SIZE_MS = 2500;
const ASK_FOR_SIZE_MS = 200;

// ------------------------------------------------------------ badge & problems

async function badge(text, title) {
  try {
    await api.action.setBadgeText({ text });
    if (text) await api.action.setBadgeBackgroundColor({ color: text === "!" ? "#b8322a" : "#18181a" });
    await api.action.setTitle({ title: title ?? "NDM downloads" });
  } catch {
    /* no toolbar button (yet) */
  }
  // Tabs with videos show their count only while there is nothing else to say.
  await repaint();
}

async function problem(err, url, isPrivate) {
  // Nothing from a private window is written down: only the button says it.
  if (isPrivate) return badge("!", "NDM could not take a download from a private window.");
  const code = err instanceof HostError ? err.code : "host_error";
  await setProblem({ code, message: err?.message ?? String(err), site: siteOf(url) });
  await badge("!", "NDM could not take a download. Open this for details.");
}

async function clearProblem() {
  await setProblem(null);
  await badge("");
}

// ------------------------------------------------------------ handing over

/** Send one download to NDM. Throws HostError when NDM did not take it. */
async function addToNdm({ url, referrer, pageUrl, filename, size, mime, replaces, name, settings, isPrivate, storeId }) {
  // A private window's cookies never leave the browser.
  const cookies = isPrivate ? [] : await cookiesFor(url, settings, storeId);
  const msg = buildAddMessage(0, {
    url,
    referrer,
    page_url: pageUrl ?? referrer,
    filename,
    size,
    mime,
    replaces,
    name,
    force: Boolean(replaces),
    user_agent: globalThis.navigator?.userAgent,
    cookies,
  });
  delete msg.id; // sendOnce numbers it
  const reply = await sendOnce(msg);
  // Nothing from a private window is written down.
  if (!isPrivate) {
    await noteJob(reply.job.id, {
      pageUrl: isHttp(pageUrl ?? referrer) ? (pageUrl ?? referrer) : null,
      host: hostOf(url),
      cookiesSent: reply.cookies_sent ?? 0,
    });
  }
  if (replaces) await dropWatch(replaces);
  return reply;
}

async function currentState(id) {
  const [item] = await api.downloads.search({ id });
  return item ?? null;
}

/** Pause the browser's download, give it to NDM, then remove it from the browser. Any failure resumes it. */
async function handOver(item, extra = {}) {
  const settings = await getSettings();
  const before = await currentState(item.id);
  if (!before || before.state !== "in_progress") return; // already finished: nothing to move
  if (isDangerous(before)) {
    if (before.paused) await api.downloads.resume(item.id).catch(() => {});
    return;
  }
  try {
    await api.downloads.pause(item.id);
  } catch {
    return;
  }
  try {
    await addToNdm({
      url: item.url,
      referrer: item.referrer,
      filename: basename(item.filename),
      // As the browser knows it now: Firefox learns the size after announcing the download.
      size: before.totalBytes > 0 ? before.totalBytes : before.fileSize,
      mime: before.mime || item.mime,
      settings,
      isPrivate: item.incognito,
      storeId: item.cookieStoreId,
      ...extra,
    });
  } catch (e) {
    // NDM did not take it: the browser carries on as if we were never here.
    await giveBack(item);
    await problem(e, item.url, item.incognito);
    return;
  }
  await api.downloads.cancel(item.id).catch(() => {});
  await api.downloads.removeFile?.(item.id).catch(() => {});
  await api.downloads.erase({ id: item.id }).catch(() => {});
  await clearProblem();
  await badge("+", "Sent to NDM");
}

/** Carry on with a paused download. Firefox cannot resume from a server without ranges: start it anew. */
async function giveBack(item) {
  try {
    await api.downloads.resume(item.id);
  } catch {
    const now = await currentState(item.id).catch(() => null);
    if (now?.state === "complete") return;
    // Our own downloads are not captured (see onCreated).
    // Only Firefox gets here with containers and private windows to keep to.
    const where = item.cookieStoreId ? { incognito: item.incognito, cookieStoreId: item.cookieStoreId } : {};
    await api.downloads.download({ url: item.url, ...where }).catch(() => {});
  }
}

function basename(path) {
  return String(path ?? "").split(/[\\/]/).pop() || undefined;
}

/** The size once the browser knows it. Chromium announces it; Firefox does not, so it is asked too. */
function waitForSize(id) {
  return new Promise((resolve) => {
    const done = (size) => {
      clearTimeout(timer);
      clearInterval(asking);
      sizeWaiters.delete(id);
      resolve(size);
    };
    const timer = setTimeout(() => done(null), WAIT_FOR_SIZE_MS);
    const asking = setInterval(async () => {
      const item = await currentState(id).catch(() => null);
      if (item?.totalBytes > 0) done(item.totalBytes);
    }, ASK_FOR_SIZE_MS);
    sizeWaiters.set(id, done);
  });
}

async function onCreated(item) {
  if (busy.has(item.id) || item.byExtensionId === api.runtime.id) return;
  if (!isHttp(item.url) || item.state !== "in_progress" || isDangerous(item)) return;
  busy.add(item.id);
  try {
    const settings = await getSettings();
    // The person asked for a new link for a failed download: this is it.
    const watch = matchRefresh(await getWatches(), { url: item.url, referrer: item.referrer }, Date.now());
    if (watch && settings.mode !== "never") {
      await handOver(item, { replaces: watch.jobId, pageUrl: item.referrer });
      return;
    }
    let size = item.totalBytes > 0 ? item.totalBytes : item.fileSize;
    let d = decide(settings, { url: item.url, referrer: item.referrer, size, sizeFinal: false });
    if (d.action === "wait") {
      size = await waitForSize(item.id);
      d = decide(settings, { url: item.url, referrer: item.referrer, size, sizeFinal: true });
    }
    if (d.action === "capture") await handOver(item);
    else if (d.action === "ask") await askAbout(item, size);
  } catch (e) {
    console.warn("NDM: capture failed", e?.message);
  } finally {
    busy.delete(item.id);
  }
}

async function askAbout(item, size) {
  const before = await currentState(item.id);
  if (!before || before.state !== "in_progress" || isDangerous(before)) return;
  // A private question needs a place in memory, or the browser just carries on.
  if (item.incognito && !api.storage.session) return;
  try {
    await api.downloads.pause(item.id);
  } catch {
    return;
  }
  const list = (await getPending()).filter((p) => p.id !== item.id);
  list.unshift({
    id: item.id,
    url: item.url,
    referrer: item.referrer ?? "",
    name: basename(item.filename) ?? hostOf(item.url),
    host: hostOf(item.url),
    size,
    at: Date.now(),
    private: Boolean(item.incognito),
  });
  await setPending(list);
  await badge("?", "A download is waiting for your decision");
}

/** The person chose in the popup. */
async function decidePending(id, choice) {
  const list = await getPending();
  const p = list.find((x) => x.id === id);
  await setPending(list.filter((x) => x.id !== id));
  if (list.length <= 1) await badge("");
  const item = await currentState(id);
  if (!item || !p) return { ok: false };
  if (choice === "ndm") await handOver(item);
  else await api.downloads.resume(id).catch(() => {});
  return { ok: true };
}

/** A video from the popup's list. Only what was found on the tab can be sent. */
async function sendVideo(tabId, url) {
  const found = await foundOn(tabId);
  const video = found?.videos.find((v) => v.url === url);
  if (!video) return { ok: false, message: "That video is no longer on the page." };
  const title = (await api.tabs.get(tabId).catch(() => null))?.title;
  try {
    await addToNdm({
      url,
      referrer: found.page,
      pageUrl: found.page,
      name: video.kind === "pieces" ? videoName(url, title, video === mainVideo(found.videos)) : undefined,
      isPrivate: found.private,
      storeId: found.storeId,
      settings: await getSettings(),
    });
  } catch (e) {
    return { ok: false, message: e?.message ?? String(e) };
  }
  await badge("+", "Sent to NDM");
  return { ok: true };
}

// ------------------------------------------------------------ wiring

startFinder();
// Writes the list down before anything else can widen what the browser allows.
getCookieSites().catch(() => {});
// Reading the notes drops the old ones.
getJobNotes().catch(() => {});

api.downloads.onCreated.addListener((item) => {
  onCreated(item);
});

api.downloads.onChanged.addListener((delta) => {
  const done = sizeWaiters.get(delta.id);
  if (done && delta.totalBytes?.current > 0) done(delta.totalBytes.current);
  else if (done && delta.state?.current && delta.state.current !== "in_progress") done(null);
});

api.runtime.onInstalled.addListener(() => {
  sayHere();
  api.contextMenus.removeAll(() => {
    api.contextMenus.create({
      id: MENU_ID,
      title: "Download with NDM",
      contexts: ["link", "video", "audio"],
    });
  });
});

api.contextMenus.onClicked.addListener(async (info, tab) => {
  if (info.menuItemId !== MENU_ID) return;
  const url = info.linkUrl || info.srcUrl;
  const isPrivate = Boolean(tab?.incognito);
  if (!isHttp(url)) {
    await problem(new HostError("bad_url", "NDM downloads web links (http or https)."), undefined, isPrivate);
    return;
  }
  try {
    const settings = await getSettings();
    const storeId = tab?.cookieStoreId;
    await addToNdm({ url, referrer: info.pageUrl, pageUrl: info.pageUrl, settings, isPrivate, storeId });
    await clearProblem();
    await badge("+", "Sent to NDM");
  } catch (e) {
    await problem(e, url, isPrivate);
  }
});

api.runtime.onMessage.addListener((msg, _sender, reply) => {
  if (msg?.type === "ndm:decide-pending") {
    decidePending(msg.id, msg.choice).then(reply, () => reply({ ok: false }));
    return true;
  }
  if (msg?.type === "ndm:send-video") {
    sendVideo(msg.tabId, msg.url).then(reply, () => reply({ ok: false }));
    return true;
  }
  if (msg?.type === "ndm:watch") {
    listen();
    reply({ ok: true });
    return false;
  }
  if (msg?.type === "ndm:clear-badge") {
    badge("").then(() => reply({ ok: true }));
    return true;
  }
  return false;
});

// A browser restart forgets download ids: drop questions about downloads that are gone.
api.runtime.onStartup.addListener(async () => {
  sayHere();
  const list = await getPending();
  const keep = [];
  for (const p of list) {
    const item = await currentState(p.id);
    if (item && item.state === "in_progress" && item.paused) keep.push(p);
  }
  await setPending(keep);
});
