// Which requests of a page are videos, as the Android page view decides it. Pure
// logic: no browser APIs in here, so Node can test it.

import { hostOf, isHttp, siteMatches } from "./logic.js";

/** Videos kept per tab, the newest. */
export const MAX_VIDEOS = 20;

/** Never offered, neither the page nor what it asks for. */
const CLOSED = ["youtube.com", "youtu.be", "youtube-nocookie.com", "googlevideo.com", "ytimg.com"];

export function isClosed(url) {
  const host = hostOf(url).replace(/\.+$/, "");
  return CLOSED.some((site) => siteMatches(host, site));
}

const WHOLE = new Set(["mp4", "m4v", "webm", "mov", "mkv", "ogv", "3gp"]);
/** Names that say nothing about the video. */
const GENERIC = new Set(["video", "videoplayback", "index", "master", "playlist", "manifest", "stream", "main"]);
const PIECE = /(^|[^a-z])(seg|segment|chunk|frag|fragment|init)([0-9]|[^a-z0-9]|$)/;

function pathOf(url) {
  try {
    return new URL(url).pathname;
  } catch {
    return "";
  }
}

const lastName = (url) => pathOf(url).split("/").pop();
const endingOf = (url) => (/\.([^.]*)$/.exec(lastName(url))?.[1] ?? "").toLowerCase();

/** One of the many short files a player puts together, by its name. */
export function isPiece(url) {
  const name = lastName(url).toLowerCase();
  return name.endsWith(".ts") || name.endsWith(".m4s") || (/\.(mp4|m4v)$/.test(name) && PIECE.test(name));
}

/** "pieces" (a playlist), "file" (a whole video), or null. */
export function videoKind(url) {
  if (!isHttp(url)) return null;
  const ending = endingOf(url);
  if (ending === "m3u8" || ending === "mpd") return "pieces";
  return WHOLE.has(ending) && !isPiece(url) ? "file" : null;
}

/** Without what could hide or fake a part of a name. */
const clean = (name) =>
  String(name ?? "")
    .replace(/[/\\:*?"<>|\p{Cc}\p{Cf}]/gu, " ")
    .replace(/^[ .]+|[ .]+$/g, "")
    .slice(0, 100);

/**
 * The name in the address, or the page's title where the address says nothing. The `main`
 * video is called what the page is called: its address is mostly a number.
 */
export function videoName(url, title, main = false) {
  let last = lastName(url);
  try {
    last = decodeURIComponent(last);
  } catch {
    /* as written */
  }
  const stem = clean(last.replace(/\.[^.]*$/, ""));
  // A title that is only the address says nothing either.
  const spoken = title && !title.includes("://") && !title.startsWith(hostOf(url)) ? clean(title) : "";
  if (main && spoken) return spoken;
  return (stem && !GENERIC.has(stem.toLowerCase()) ? stem : "") || spoken || stem || hostOf(url);
}

const bare = (url) => String(url).split("#")[0].split("?")[0];

/** A size named in an address: `720p`, `1280x720`. */
const SIZE = /(^|[^a-z0-9])([0-9]{3,4}p|[0-9]{3,4}x[0-9]{3,4})([^a-z0-9]|$)/;

/**
 * Whether `url` is one of the sizes of the playlist `master`, by their names. It lies next to
 * or under it, and the other is a `master.m3u8`, or its name goes on where that one ends
 * (`hls.m3u8`, `hls-720p-1a2b.m3u8`), or it alone names a size.
 */
function isVariant(url, master) {
  if (endingOf(url) !== "m3u8" || endingOf(master) !== "m3u8" || bare(url) === bare(master)) return false;
  const name = lastName(master).toLowerCase();
  const folder = bare(master).slice(0, -name.length);
  if (!bare(url).startsWith(folder)) return false;
  if (name === "master.m3u8") return true;
  const rest = bare(url).slice(folder.length).toLowerCase();
  const stem = name.slice(0, -".m3u8".length);
  if (!stem || SIZE.test(stem)) return false;
  return SIZE.test(rest) || (rest.startsWith(stem) && "-_".includes(rest[stem.length]));
}

/** How likely a video is what the page is about: streamed, and not from another site's frame. */
const weight = (video) => (video.kind === "pieces" ? 4 : 0) - (video.elsewhere ? 2 : 0);

/** The video the page is about; undefined when that cannot be told. */
export function mainVideo(list) {
  const [best, next] = likelyFirst(list);
  if (!best || !next) return best;
  return weight(best) > 0 && weight(best) - weight(next) >= 2 ? best : undefined;
}

/** The likely ones first; those alike, the newest first. */
export function likelyFirst(list) {
  return [...list].reverse().sort((a, b) => weight(b) - weight(a));
}

/** `list` with `video` in it: one entry per film, newest last. */
export function addVideo(list, video) {
  if (list.some((v) => isVariant(video.url, v.url))) return list;
  const old = list.find((v) => bare(v.url) === bare(video.url));
  // The page itself asked for it too.
  const all = old ? { ...video, elsewhere: Boolean(video.elsewhere && old.elsewhere) } : video;
  const now = [...list.filter((v) => v !== old && !isVariant(v.url, video.url)), all];
  if (now.length <= MAX_VIDEOS) return now;
  // Full of ads: the least likely one goes, the oldest of those alike.
  const least = now.reduce((a, b) => (weight(b) < weight(a) ? b : a));
  return now.filter((v) => v !== least);
}

/** Whether two addresses are of one site: `cdn.example.org` and `www.example.org`. */
export function sameSite(a, b) {
  return siteOf(a) === siteOf(b);
}

function siteOf(url) {
  const host = hostOf(url).replace(/\.+$/, "");
  const parts = host.split(".");
  if (host.startsWith("[") || parts.every((p) => /^[0-9]+$/.test(p))) return host;
  // `example.co.uk`: a short name before a country is not the site yet.
  const n = parts.length > 2 && parts.at(-1).length === 2 && parts.at(-2).length <= 3 ? 3 : 2;
  return parts.slice(-n).join(".");
}

/** Two addresses of one page: the fragment does not count. */
export function samePage(a, b) {
  return String(a ?? "").split("#")[0] === String(b ?? "").split("#")[0];
}
