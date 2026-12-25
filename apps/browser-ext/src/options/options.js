import { isFinding, turnFindingOff, turnFindingOn } from "../lib/finder.js";
import { api } from "../lib/host.js";
import { normalizeSettings, normalizeSite } from "../lib/logic.js";
import {
  addCookieSite,
  getCookieSites,
  getSettings,
  removeCookieSite,
  saveSettings,
  siteOrigins,
} from "../lib/store.js";

const $ = (id) => document.getElementById(id);
let settings = normalizeSettings({});
let savedTimer = 0;

function saved(text = "Saved.") {
  $("saved").textContent = text;
  clearTimeout(savedTimer);
  savedTimer = setTimeout(() => ($("saved").textContent = ""), 2500);
}

function show() {
  for (const r of document.querySelectorAll('input[name="mode"]')) r.checked = r.value === settings.mode;
  $("threshold").value = String(settings.thresholdMb);
  $("threshold").disabled = settings.mode === "always" || settings.mode === "never";
  $("excluded").value = settings.excludedSites.join("\n");
  $("cookies").checked = settings.sendCookies;
}

async function change(patch) {
  settings = await saveSettings({ ...settings, ...patch });
  show();
  saved();
}

for (const r of document.querySelectorAll('input[name="mode"]')) {
  r.addEventListener("change", () => r.checked && change({ mode: r.value }));
}
$("threshold").addEventListener("change", () => {
  const n = Number($("threshold").value);
  change({ thresholdMb: Number.isFinite(n) && n >= 0 ? n : settings.thresholdMb });
});
$("excluded").addEventListener("change", () => change({ excludedSites: $("excluded").value.split(/\r?\n/) }));
$("cookies").addEventListener("change", () => change({ sendCookies: $("cookies").checked }));

// ------------------------------------------------------------ finding videos

$("find-videos").addEventListener("change", async () => {
  if ($("find-videos").checked) {
    // First thing in the click, as the browser requires.
    const ok = await turnFindingOn();
    if (ok) await api.runtime.sendMessage({ type: "ndm:watch" });
    else $("find-videos").checked = false;
    saved(ok ? "NDM now lists the videos on pages you open." : "The browser did not allow it.");
    return;
  }
  const lost = await turnFindingOff();
  saved(lost.length ? `Off. Allow cookies again for: ${lost.join(", ")}` : "Off.");
  await renderAllowed();
});

// ------------------------------------------------------------ cookie access per site

async function renderAllowed() {
  const sites = await getCookieSites();
  const ul = $("allowed");
  ul.replaceChildren();
  $("none-allowed").hidden = sites.length > 0;
  for (const site of sites) {
    const li = document.createElement("li");
    const name = document.createElement("span");
    name.textContent = site;
    const b = document.createElement("button");
    b.type = "button";
    b.className = "quiet";
    b.textContent = "Remove";
    b.setAttribute("aria-label", `Stop sharing cookies for ${site}`);
    b.addEventListener("click", async () => {
      await removeCookieSite(site);
      saved(`NDM no longer gets cookies for ${site}.`);
      await renderAllowed();
    });
    li.append(name, b);
    ul.append(li);
  }
}

$("allow").addEventListener("click", async () => {
  const site = normalizeSite($("site").value);
  if (!site) {
    saved("Type a site such as example.com.");
    return;
  }
  // Inside the click, as the browser requires.
  const ok = await api.permissions.request({ permissions: ["cookies"], origins: siteOrigins(site) });
  if (!ok) {
    saved("The browser did not allow it, so NDM sends no cookies for this site.");
    return;
  }
  await addCookieSite(site);
  $("site").value = "";
  if (!settings.sendCookies) await change({ sendCookies: true });
  saved(`NDM can now get cookies for ${site} when a download needs them.`);
  await renderAllowed();
});

settings = await getSettings();
show();
$("find-videos").checked = await isFinding();
await renderAllowed();

$("form").addEventListener("submit", (e) => e.preventDefault());
