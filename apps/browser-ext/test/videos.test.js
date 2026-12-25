// Finding videos on pages: which addresses count, and the watcher against a made-up browser.
import assert from "node:assert/strict";
import test from "node:test";

import { MAX_VIDEOS, addVideo, isClosed, isPiece, likelyFirst, mainVideo, samePage, sameSite, videoKind, videoName } from "../src/lib/videos.js";

test("playlists and whole videos by name, pieces never", () => {
  assert.equal(videoKind("https://x.org/a/Master.M3U8?t=1"), "pieces");
  assert.equal(videoKind("https://x.org/a/manifest.mpd"), "pieces");
  assert.equal(videoKind("https://x.org/a/film.mp4"), "file");
  assert.equal(videoKind("https://x.org/a/film.webm#t=2"), "file");
  for (const no of ["https://x.org/a.ts", "https://x.org/a.m4s", "https://x.org/seg-12.mp4", "https://x.org/init.mp4", "https://x.org/page?f=a.mp4", "blob:https://x.org/1", "data:video/mp4,x"]) {
    assert.equal(videoKind(no), null, no);
  }
  assert.ok(isPiece("https://x.org/chunk_3.m4v"));
  assert.ok(!isPiece("https://x.org/segovia.mp4"));
});

test("closed sites", () => {
  for (const no of ["https://youtube.com/w", "https://m.youtube.com./w", "https://youtu.be/x", "https://www.youtube-nocookie.com/embed/x", "https://r1.googlevideo.com/videoplayback"]) {
    assert.ok(isClosed(no), no);
  }
  assert.ok(!isClosed("https://notyoutube.com/x.mp4"));
});

test("names", () => {
  assert.equal(videoName("https://x.org/My%20Film.mp4", "Page"), "My Film");
  assert.equal(videoName("https://x.org/v/master.m3u8", "A: page"), "A  page");
  assert.equal(videoName("https://x.org/v/master.m3u8", "https://x.org/v"), "master");
  assert.equal(videoName("https://x.org/", ""), "x.org");
});

test("one entry per file, and no sizes of a master playlist", () => {
  const v = (url) => ({ url });
  const urls = (list) => list.map((x) => x.url);
  let list = addVideo([], v("https://x.org/f/720/index.m3u8"));
  list = addVideo(list, v("https://x.org/f/master.m3u8"));
  list = addVideo(list, v("https://x.org/f/1080/index.m3u8"));
  list = addVideo(list, v("https://x.org/f/clip.mp4?a=1"));
  list = addVideo(list, v("https://x.org/f/clip.mp4?a=2"));
  assert.deepEqual(urls(list), ["https://x.org/f/master.m3u8", "https://x.org/f/clip.mp4?a=2"]);
  for (let i = 0; i < 40; i++) list = addVideo(list, v(`https://x.org/${i}.mp4`));
  assert.equal(list.length, MAX_VIDEOS);
  assert.ok(samePage("https://x.org/a#one", "https://x.org/a#two"));
  assert.ok(!samePage("https://x.org/a?v=1", "https://x.org/a?v=2"));
});

const pieces = (url, elsewhere = false) => ({ url, kind: "pieces", elsewhere });
const file = (url, elsewhere = false) => ({ url, kind: "file", elsewhere });
const fold = (list) => list.reduce(addVideo, []);

test("the main video is told from ads and previews", () => {
  const film = pieces("https://m.cdn.net/v/master.m3u8");
  const ads = [file("https://ads.net/1_video.mp4", true), file("https://cdn.net/mp4_720.mp4")];
  for (const list of [[...ads, film], [film, ...ads]]) {
    assert.equal(mainVideo(list), film);
    assert.equal(likelyFirst(list)[0], film);
    assert.equal(likelyFirst(list).at(-1), ads[0]);
  }
  // Played by another site's frame, among ads; and against the page's own.
  const framed = pieces("https://player.net/f/master.m3u8", true);
  assert.equal(mainVideo([...ads, framed]), framed);
  assert.equal(mainVideo([framed, film]), film);
  // Alike: not guessed. A single one is it.
  assert.equal(mainVideo([file("https://a.net/1.mp4"), file("https://a.net/2.mp4")]), undefined);
  assert.equal(mainVideo([ads[1]]), ads[1]);
  assert.equal(mainVideo([]), undefined);
  const many = fold([film, ...Array.from({ length: 50 }, (_, i) => file(`https://ads.net/${i}.mp4`, true))]);
  assert.equal(many.length, MAX_VIDEOS);
  assert.equal(mainVideo(many), film);
  // The page asked for it too.
  assert.equal(fold([file("https://a.net/1.mp4?t=1", true), file("https://a.net/1.mp4?t=2")])[0].elsewhere, false);
  assert.equal(videoName("https://a.net/hls.m3u8", "A walk", true), "A walk");
  assert.equal(videoName("https://a.net/hls.m3u8", "", true), "hls");
});

test("the sizes of one film are one entry", () => {
  const hls = (name) => pieces(`https://cdn.net/f/12/${name}?t=1`);
  const film = hls("hls.m3u8");
  const sizes = [hls("hls-360p-3e232.m3u8"), hls("hls-480p-6a73c.m3u8"), hls("hls-1080p-039d3.m3u8")];
  for (const order of [[film, ...sizes], [...sizes, film]]) assert.deepEqual(fold(order).map((v) => v.url), [film.url]);
  assert.equal(fold([hls("index.m3u8"), hls("720p/index.m3u8"), hls("v_1280x720.m3u8")]).length, 1);
  assert.equal(fold([hls("one.m3u8"), hls("two.m3u8")]).length, 2);
  assert.equal(fold([hls("film1.m3u8"), hls("film12.m3u8")]).length, 2);
  assert.equal(fold(sizes).length, 3);
});

test("sites", () => {
  assert.ok(sameSite("https://cdn.example.org/a", "https://www.example.org/b"));
  assert.ok(!sameSite("https://a.co.uk/", "https://b.co.uk/"));
  assert.ok(!sameSite("http://10.0.0.1/", "http://10.1.0.1/"));
});

// ---------------------------------------------------------------- the watcher

function area(data = {}) {
  return {
    data,
    get: async (key) => (key === null ? { ...data } : key in data ? { [key]: structuredClone(data[key]) } : {}),
    set: async (o) => void Object.assign(data, structuredClone(o)),
    remove: async (key) => void delete data[key],
  };
}

const badges = new Map();
const granted = new Set();
const local = area();
const session = area();
const tabs = new Map();
globalThis.chrome = {
  storage: { local, session },
  permissions: {
    contains: async (p) => [...(p.permissions ?? []), ...(p.origins ?? [])].every((x) => granted.has(x) || (x.includes("://") && granted.has(`${x.split("://")[0]}://*/*`))),
    request: async (p) => ([...(p.permissions ?? []), ...(p.origins ?? [])].forEach((x) => granted.add(x)), true),
    remove: async (p) => ([...(p.permissions ?? []), ...(p.origins ?? [])].forEach((x) => granted.delete(x)), true),
    getAll: async () => ({ origins: [...granted].filter((x) => x.includes("://")) }),
  },
  tabs: { get: async (id) => tabs.get(id) },
  action: {
    getBadgeText: async () => "",
    setBadgeText: async ({ tabId, text }) => void badges.set(tabId, text),
    setBadgeBackgroundColor: async () => {},
  },
};

const finder = await import("../src/lib/finder.js");
const store = await import("../src/lib/store.js");

const PAGE = "https://example.org/watch";
const open = (tabId, url, extra = {}) => {
  tabs.set(tabId, { url, title: "A page", ...extra });
  return finder.onRequest({ tabId, type: "main_frame", url });
};
const ask = (tabId, url, extra = {}) => finder.onRequest({ tabId, type: "xmlhttprequest", url, initiator: "https://example.org", ...extra });
const names = async (tabId) => ((await finder.foundOn(tabId))?.videos ?? []).map((v) => v.url);

test("nothing is listed until it is turned on", async () => {
  await open(1, PAGE);
  await ask(1, "https://cdn.net/a.m3u8");
  assert.deepEqual(await names(1), []);
});

test("videos are listed per tab, in memory, and forgotten with the page", async () => {
  assert.equal(await finder.turnFindingOn(), true);
  await open(1, PAGE);
  await ask(1, "https://cdn.net/v/master.m3u8");
  await ask(1, "https://cdn.net/v/seg1.ts");
  await ask(1, "https://cdn.net/app.js");
  await ask(-1, "https://cdn.net/other.mp4");
  assert.deepEqual(await names(1), ["https://cdn.net/v/master.m3u8"]);
  assert.equal((await finder.foundOn(1)).page, PAGE);
  assert.equal(badges.get(1), "1");
  assert.ok(!JSON.stringify(local.data).includes("cdn.net"), "not on disk");

  await finder.onTabUpdated(1, { url: `${PAGE}#part` });
  assert.equal((await names(1)).length, 1, "the same page");
  await finder.onTabUpdated(1, { url: "https://example.org/next" });
  assert.deepEqual(await names(1), []);
  assert.equal(badges.get(1), null);

  await ask(1, "https://cdn.net/a.mp4");
  await open(1, PAGE);
  assert.deepEqual(await names(1), [], "a reload starts over");
  await ask(1, "https://cdn.net/a.mp4");
  await finder.onTabGone(1);
  assert.equal(await finder.foundOn(1), null);
});

test("what another site's frame asks for is marked", async () => {
  await open(5, PAGE);
  await ask(5, "https://ads.net/a.mp4", { frameId: 7, initiator: "https://ads.net" });
  await ask(5, "https://cdn.net/v/master.m3u8", { frameId: 0 });
  await ask(5, "https://cdn.net/b.mp4", { frameId: 8, initiator: "https://player.example.org" });
  const { videos } = await finder.foundOn(5);
  assert.deepEqual(videos.map((v) => v.elsewhere), [true, false, false]);
  assert.equal(mainVideo(videos).url, "https://cdn.net/v/master.m3u8");
  await finder.onTabGone(5);
});

test("nothing on closed sites: not the page, not the request, not a player inside", async () => {
  await open(2, "https://www.youtube.com/watch?v=1");
  await ask(2, "https://cdn.net/a.mp4");
  await open(3, PAGE);
  await ask(3, "https://r1.googlevideo.com/a.mp4");
  await ask(3, "https://cdn.net/b.mp4", { initiator: "https://www.youtube-nocookie.com" });
  assert.deepEqual([...(await names(2)), ...(await names(3))], []);
});

test("a private tab is marked, so that nothing of it is written down", async () => {
  await open(4, PAGE, { incognito: true });
  await ask(4, "https://cdn.net/a.mp4");
  assert.equal((await finder.foundOn(4)).private, true);
});

test("access to all sites does not allow cookies everywhere", async () => {
  granted.add("cookies");
  await local.set({ cookieSites: ["allowed.org"] });
  granted.add("https://allowed.org/*");
  assert.equal(await store.hasCookieAccess("https://allowed.org/x"), true);
  assert.equal(await store.hasCookieAccess("https://other.org/x"), false);
});

test("turned off, the lists go and so does the access", async () => {
  granted.delete("https://allowed.org/*");
  assert.deepEqual(await finder.turnFindingOff(), ["allowed.org"]);
  assert.equal(granted.has("webRequest"), false);
  await finder.forgetAll();
  assert.equal(Object.keys(session.data).length, 0);
  assert.equal(await finder.isFinding(), false);
});

test("sites allowed before the list was kept are taken over", async () => {
  delete local.data.cookieSites;
  granted.add("https://old.org/*").add("http://old.org/*").add("https://*/*");
  assert.deepEqual(await store.getCookieSites(), ["old.org"]);
});
