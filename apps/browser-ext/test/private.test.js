// The background script against a made-up browser: private windows, containers, risky files.
import assert from "node:assert/strict";
import test from "node:test";

import { goneNotes, isDangerous } from "../src/lib/logic.js";

const area = () => {
  const data = {};
  return {
    data,
    get: async (key) => (key === null ? { ...data } : { [key]: data[key] }),
    set: async (values) => Object.assign(data, structuredClone(values)),
    remove: async (key) => delete data[key],
  };
};
const event = () => {
  const all = [];
  return { addListener: (f) => all.push(f), fire: (...a) => Promise.all(all.map((f) => f(...a))) };
};

const local = area();
const session = area();
const sent = [];
const cookieAsks = [];
const items = new Map();
let refuse = false;

globalThis.chrome = {
  runtime: {
    id: "me",
    sendNativeMessage: async (_host, msg) => {
      sent.push(msg);
      return refuse
        ? { ok: false, error: { code: "daemon_error", message: "no" } }
        : { ok: true, job: { id: `job-${sent.length}` }, cookies_sent: 0 };
    },
    onInstalled: event(),
    onMessage: event(),
    onStartup: event(),
  },
  storage: { local, session, onChanged: event() },
  action: {
    setBadgeText: async () => {},
    setBadgeBackgroundColor: async () => {},
    setTitle: async () => {},
    getBadgeText: async () => "",
    getBadgeBackgroundColor: async () => [0, 0, 0, 0],
  },
  permissions: { contains: async () => true, getAll: async () => ({ origins: [] }), onAdded: event(), onRemoved: event() },
  cookies: {
    getAll: async (q) => {
      cookieAsks.push(q);
      return [];
    },
  },
  downloads: {
    onCreated: event(),
    onChanged: event(),
    search: async ({ id }) => (items.has(id) ? [items.get(id)] : []),
    pause: async (id) => (items.get(id).paused = true),
    resume: async (id) => (items.get(id).paused = false),
    cancel: async (id) => (items.get(id).state = "interrupted"),
    removeFile: async () => {},
    erase: async () => {},
  },
  contextMenus: { onClicked: event(), removeAll: () => {}, create: () => {} },
  tabs: { onUpdated: event(), onRemoved: event(), onReplaced: event() },
};

local.data.cookieSites = ["x.org"];
local.data.settings = { mode: "always", sendCookies: true };
local.data.jobs = { old: { at: Date.now() - 31 * 24 * 3600 * 1000 }, new: { at: Date.now() } };
await import("../src/background.js");

const settled = () => new Promise((r) => setTimeout(r, 30));
let next = 0;
async function download(extra) {
  const id = ++next;
  const item = { id, url: "https://x.org/secret.zip", referrer: "https://x.org/page", state: "in_progress", totalBytes: 9e6, filename: "/d/secret.zip", danger: "safe", ...extra };
  items.set(id, item);
  await chrome.downloads.onCreated.fire(item);
  await settled();
  return item;
}
const written = () => JSON.stringify(local.data);

test("old notes are forgotten at start", () => {
  assert.deepEqual(Object.keys(local.data.jobs), ["new"]);
});

test("a private window leaves nothing written and sends no cookies", async () => {
  await download({ incognito: true });
  await chrome.contextMenus.onClicked.fire({ menuItemId: "ndm-download", linkUrl: "https://x.org/secret.zip", pageUrl: "https://x.org/page" }, { incognito: true });
  assert.equal(sent.length, 2);
  assert.equal(cookieAsks.length, 0);
  assert.ok(!written().includes("secret") && !written().includes("/page"), written());

  refuse = true;
  await download({ incognito: true });
  await chrome.contextMenus.onClicked.fire({ menuItemId: "ndm-download", linkUrl: "https://x.org/secret.zip" }, { incognito: true });
  refuse = false;
  assert.equal(local.data.problem, undefined);

  local.data.settings = { mode: "ask", thresholdMb: 1 };
  const item = await download({ incognito: true });
  local.data.settings = { mode: "always", sendCookies: true };
  assert.ok(item.paused);
  assert.ok(!written().includes("secret"), written());
  assert.equal(session.data.pending[0].name, "secret.zip");
});

test("a container's download sends the container's cookies", async () => {
  cookieAsks.length = 0;
  await download({ cookieStoreId: "firefox-container-2" });
  await chrome.contextMenus.onClicked.fire({ menuItemId: "ndm-download", linkUrl: "https://x.org/a.zip" }, { cookieStoreId: "firefox-container-3" });
  assert.deepEqual(cookieAsks.map((q) => q.storeId), ["firefox-container-2", "firefox-container-3"]);
});

test("a file the browser has doubts about stays in the browser", async () => {
  const before = sent.length;
  const item = await download({ danger: "content" });
  assert.equal(sent.length, before);
  assert.equal(item.state, "in_progress");
  assert.ok(!item.paused);
  for (const fine of [{}, { danger: "safe" }, { danger: "accepted" }]) assert.ok(!isDangerous(fine));
});

test("only a whole list says that a download is gone", () => {
  const notes = { a: {}, b: {} };
  assert.deepEqual(goneNotes(notes, { total: 1, jobs: [{ id: "a" }] }), ["b"]);
  assert.deepEqual(goneNotes(notes, { total: 2, jobs: [{ id: "a" }] }), []);
});
