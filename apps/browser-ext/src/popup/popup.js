// The toolbar popup: recent NDM downloads with live progress, a way to get a new
// link for one that expired, and a per-site switch. Names and links come from the
// web, so everything is written with textContent, never as HTML.

import { foundOn, isFinding, turnFindingOn } from "../lib/finder.js";
import { api, HostError, HostPort, hello } from "../lib/host.js";
import { likelyFirst, mainVideo, videoName } from "../lib/videos.js";
import {
  applyEvent,
  barCells,
  canRefresh,
  cookieSite,
  detailLine,
  figures,
  hostOf,
  installCommand,
  isHttp,
  isExcluded,
  formatBytes,
  goneNotes,
  percent,
  problemLine,
  stateLabel,
  toggleAction,
  toggleSite,
} from "../lib/logic.js";
import {
  addWatch,
  forgetJob,
  getJobNotes,
  getPending,
  getProblem,
  getSettings,
  hasCookieAccess,
  requestCookieAccess,
  saveSettings,
  setProblem,
} from "../lib/store.js";

const $ = (id) => document.getElementById(id);
const els = new Map(); // job id -> <li>
let port = null;
let rows = [];
let notes = {};
let settings = null;
let previous = new Map(); // job id -> state, to announce what finished

// ---------------------------------------------------------------- helpers

function say(text, bad = false) {
  const s = $("status");
  s.textContent = text;
  s.classList.toggle("bad", bad);
  s.hidden = !text;
}

function el(tag, className, text) {
  const e = document.createElement(tag);
  if (className) e.className = className;
  if (text !== undefined) e.textContent = text;
  return e;
}

function setText(node, text) {
  if (node.textContent !== text) node.textContent = text;
}

function button(label, onClick, cls = "") {
  const b = el("button", cls, label);
  b.type = "button";
  b.addEventListener("click", onClick);
  return b;
}

const hostNoPort = (h) => String(h ?? "").replace(/:\d+$/, "");

// ---------------------------------------------------------------- rows

function buildRow(row) {
  const li = el("li", "row");
  li.dataset.id = row.id;
  li.append(el("div", "name"));
  const meta = el("div", "meta");
  meta.append(el("span", "where secondary"), el("span", "figure"));
  li.append(meta);
  const bar = el("div", "bar");
  bar.setAttribute("role", "progressbar");
  bar.setAttribute("aria-valuemin", "0");
  bar.setAttribute("aria-valuemax", "100");
  li.append(bar);
  const line = el("div", "meta");
  line.append(el("span", "state"));
  li.append(line, el("p", "why secondary"), el("div", "actions"));
  return li;
}

function paintBar(bar, row) {
  const cells = barCells(row);
  while (bar.children.length < cells.length) bar.append(document.createElement("i"));
  while (bar.children.length > cells.length) bar.lastChild.remove();
  cells.forEach((c, i) => {
    const cls = c.kind === "live" && c.pct > 0 ? "live some" : c.kind === "empty" ? "none" : c.kind;
    const node = bar.children[i];
    if (node.className !== cls) node.className = cls;
    node.style.setProperty("--pct", `${c.pct}%`);
    node.setAttribute("aria-hidden", "true");
  });
}

function updateRow(li, row) {
  const q = (s) => li.querySelector(s);
  setText(q(".name"), row.name || row.host || "Download");
  setText(q(".where"), row.host ?? "");
  setText(q(".figure"), figures(row));
  const bar = q(".bar");
  const pct = percent(row);
  if (pct === null) bar.removeAttribute("aria-valuenow");
  else bar.setAttribute("aria-valuenow", String(pct));
  const label = stateLabel(row);
  bar.setAttribute("aria-label", `${row.name || "Download"}: ${label}`);
  bar.setAttribute("aria-valuetext", [label, pct === null ? "" : `${pct}%`, figures(row)].filter(Boolean).join(", "));
  paintBar(bar, row);
  const state = q(".state");
  setText(state, pct !== null && row.state === "downloading" ? `${label}, ${pct}%` : label);
  state.className = "state" + (row.state === "failed" ? " bad" : row.state === "waiting" ? " wait" : "");
  setText(q(".why"), detailLine(row));
  q(".why").hidden = !detailLine(row);
  paintActions(q(".actions"), row);
}

/** Buttons are rebuilt only when the set of actions changes, so focus stays put while numbers tick. */
function paintActions(box, row) {
  const toggle = toggleAction(row);
  const refresh = canRefresh(row, notes[row.id]);
  const key = `${toggle ?? ""}|${refresh}|${row.state === "failed" && row.fail_class === "needs_input" ? "cookies" : ""}`;
  if (box.dataset.key === key) return;
  box.dataset.key = key;
  box.replaceChildren();
  if (toggle) {
    box.append(
      button(toggle === "pause" ? "Pause" : "Resume", () => act(row.id, toggle)),
    );
  }
  if (refresh) {
    box.append(button("Open the page again to get a new link", () => refreshLink(row), "primary"));
    if (settings && !settings.sendCookies) {
      box.append(button("Share this site's cookies with NDM", () => allowCookies(`https://${hostNoPort(row.host)}/`)));
    }
  }
}

async function act(id, action) {
  try {
    await port.request({ type: "job_action", job_id: id, action });
  } catch (e) {
    say(e.message, true);
  }
}

async function refreshLink(row) {
  const note = notes[row.id];
  const pageHost = hostOf(note.pageUrl);
  await addWatch({
    jobId: row.id,
    host: hostNoPort(row.host),
    pageHost,
    until: Date.now() + 15 * 60 * 1000,
  });
  await api.tabs.create({ url: note.pageUrl });
  say("Start the download again on that page. NDM takes it from there and replaces this one.");
}

async function allowCookies(url) {
  const granted = await requestCookieAccess(url);
  if (!granted) {
    say("The browser did not allow it, so NDM sends no cookies for this site.");
    return false;
  }
  settings = await saveSettings({ ...settings, sendCookies: true });
  say("Allowed. The next link you open on that site goes to NDM with its cookies.");
  renderRows();
  return true;
}

/** Its own place, not the status line: news from NDM clears that one. */
async function showProblem(problem) {
  $("problem-line").textContent = problemLine(problem);
  $("problem").hidden = false;
  const site = cookieSite(problem);
  if (!site || (settings.sendCookies && (await hasCookieAccess(site)))) return;
  const share = $("share-cookies");
  share.hidden = false;
  share.addEventListener("click", async () => {
    if (await allowCookies(site)) share.hidden = true;
  });
}

function announce(next) {
  for (const r of next) {
    const was = previous.get(r.id);
    if (was && was !== r.state) {
      if (r.state === "done") say(`${r.name} finished.`);
      else if (r.state === "failed") say(`${r.name} failed.`, true);
    }
    previous.set(r.id, r.state);
  }
}

function renderRows() {
  const list = $("rows");
  const keep = new Set(rows.map((r) => r.id));
  for (const [id, li] of els) {
    if (!keep.has(id)) {
      li.remove();
      els.delete(id);
    }
  }
  let anchor = null;
  for (const row of rows) {
    let li = els.get(row.id);
    if (!li) {
      li = buildRow(row);
      els.set(row.id, li);
    }
    updateRow(li, row);
    // Only touch the DOM order when it is wrong, so a focused button is never moved.
    const want = anchor ? anchor.nextSibling : list.firstChild;
    if (want !== li) list.insertBefore(li, want);
    anchor = li;
  }
  $("empty").hidden = rows.length > 0 || !$("setup").hidden;
}

// ---------------------------------------------------------------- pending (ask mode)

async function renderPending() {
  const list = await getPending();
  const ul = $("pending");
  ul.replaceChildren();
  $("pending-section").hidden = list.length === 0;
  for (const p of list) {
    const li = el("li", "row");
    li.append(el("div", "name", p.name || p.host));
    li.append(el("div", "secondary", [p.host, p.size > 0 ? formatBytes(p.size) : ""].filter(Boolean).join(" · ")));
    const actions = el("div", "actions");
    const decide = async (choice) => {
      await api.runtime.sendMessage({ type: "ndm:decide-pending", id: p.id, choice });
      await renderPending();
      if (choice === "ndm") setTimeout(refreshList, 600);
    };
    actions.append(button("Send to NDM", () => decide("ndm"), "primary"), button("Keep in the browser", () => decide("browser")));
    li.append(actions);
    ul.append(li);
  }
}

// ---------------------------------------------------------------- videos on the page

async function renderVideos(tabId, title) {
  const on = await isFinding();
  $("find").hidden = on;
  const found = on && tabId !== undefined ? await foundOn(tabId) : null;
  const videos = found?.videos ?? [];
  $("videos-section").hidden = videos.length === 0;
  const ul = $("videos");
  ul.replaceChildren();
  const best = mainVideo(videos);
  for (const video of best ? [best, ...likelyFirst(videos).filter((v) => v !== best)] : likelyFirst(videos)) {
    const main = video === best;
    if (best && !main && !ul.querySelector(".others")) ul.append(el("li", "row others secondary", "Others, often ads and previews"));
    const li = el("li", main ? "row main" : "row");
    li.append(el("div", "name", main ? videoName(video.url, title, true) : video.name));
    const kind = main ? "Main video" : video.kind === "pieces" ? "Sent in pieces" : "One file";
    li.append(el("div", "secondary", `${hostOf(video.url)} · ${kind}`));
    const actions = el("div", "actions");
    const send = button("Download with NDM", async () => {
      send.disabled = true;
      say("Sending to NDM…");
      const reply = await api.runtime.sendMessage({ type: "ndm:send-video", tabId, url: video.url });
      send.disabled = false;
      say(reply?.ok ? "Sent to NDM." : (reply?.message ?? "NDM didn't answer."), !reply?.ok);
      if (reply?.ok) setTimeout(refreshList, 600);
    });
    actions.append(send);
    li.append(actions);
    ul.append(li);
  }
}

async function setupVideos() {
  const [tab] = await api.tabs.query({ active: true, currentWindow: true }).catch(() => []);
  $("find-on").addEventListener("click", async () => {
    // First thing in the click, as the browser requires.
    if (!(await turnFindingOn())) {
      say("The browser did not allow it, so NDM does not look for videos.");
      return;
    }
    await api.runtime.sendMessage({ type: "ndm:watch" });
    await renderVideos(tab?.id, tab?.title);
    say("On. Reload the page to see its videos.");
  });
  api.storage.onChanged.addListener((changes, area) => {
    if (area === "session" && changes[`videos:${tab?.id}`]) renderVideos(tab?.id, tab?.title);
  });
  await renderVideos(tab?.id, tab?.title);
}

// ---------------------------------------------------------------- connection

function showSetup(e) {
  const code = e instanceof HostError ? e.code : "host_error";
  const line = $("setup-line");
  const cmd = $("setup-command");
  cmd.parentElement.hidden = false;
  cmd.textContent = installCommand();
  if (code === "host_missing") {
    line.textContent = "NDM isn't connected to this browser yet. Run this once in a terminal, then try again:";
  } else if (code === "daemon_unavailable") {
    line.textContent = "NDM isn't running and couldn't be started. Open NDM, then try again.";
    cmd.parentElement.hidden = true;
  } else if (code === "host_version") {
    line.textContent = e.message;
    cmd.parentElement.hidden = true;
  } else if (code === "version_mismatch") {
    line.textContent = "NDM was updated but the old copy is still running. Quit NDM completely, open it again, then try again.";
    cmd.parentElement.hidden = true;
  } else {
    line.textContent = `Couldn't reach NDM: ${e.message}`;
    cmd.parentElement.hidden = true;
  }
  $("setup").hidden = false;
  $("empty").hidden = true;
}

async function refreshList() {
  if (!port || port.closed) return;
  try {
    const r = await port.request({ type: "list", limit: 30 });
    rows = applyEvent([], { jobs: r.jobs });
    announce(rows);
    renderRows();
    if (Object.keys(notes).length) await forget(goneNotes(notes, await port.request({ type: "list", limit: 100 })));
  } catch (e) {
    say(e.message, true);
  }
}

/** Downloads that NDM no longer has leave no note behind. */
async function forget(ids) {
  const mine = ids.filter((id) => notes[id]);
  if (!mine.length) return;
  for (const id of mine) delete notes[id];
  await forgetJob(...mine);
}

function onEvent(ev) {
  if (ev.event === "jobs") {
    rows = applyEvent(rows, ev);
    forget(ev.removed ?? []);
    announce(rows);
    renderRows();
  } else if (ev.event === "connection") {
    if (ev.state === "disconnected") say("Can't reach NDM. Trying again…", true);
    else say("");
  }
}

async function connect() {
  $("setup").hidden = true;
  say("");
  try {
    port?.close();
    port = new HostPort({
      onEvent,
      onClose: (e) => {
        if (!$("setup").hidden) return;
        showSetup(e);
      },
    });
    await hello((m) => port.request(m));
    await refreshList();
    await port.request({ type: "subscribe" });
  } catch (e) {
    showSetup(e);
  }
}

// ---------------------------------------------------------------- site switch

async function setupSiteToggle() {
  let tab;
  try {
    [tab] = await api.tabs.query({ active: true, currentWindow: true });
  } catch {
    return;
  }
  const host = tab && isHttp(tab.url) ? hostOf(tab.url) : "";
  if (!host) return;
  const box = $("site-capture");
  $("site-toggle").hidden = false;
  $("site-label").textContent = `Send downloads from ${host} to NDM`;
  box.checked = !isExcluded(settings, { url: tab.url });
  box.disabled = settings.mode === "never";
  box.addEventListener("change", async () => {
    settings = await saveSettings(toggleSite(settings, host, box.checked));
    say(box.checked ? `Downloads from ${host} go to NDM again.` : `Downloads from ${host} stay with the browser.`);
  });
}

// ---------------------------------------------------------------- start

async function start() {
  api.runtime.sendMessage({ type: "ndm:clear-badge" }).catch(() => {});
  $("open-app").addEventListener("click", async () => {
    try {
      await port.request({ type: "open_app" });
    } catch (e) {
      say(e.code === "app_not_found" ? e.message : "NDM isn't connected yet.", true);
    }
  });
  $("retry").addEventListener("click", connect);
  settings = await getSettings();
  notes = await getJobNotes();
  const problem = await getProblem();
  await renderPending();
  await setupSiteToggle();
  await setupVideos();
  await connect();
  if (problem && $("setup").hidden) await showProblem(problem);
  await setProblem(null);
  window.addEventListener("pagehide", () => port?.close());
}

start();
