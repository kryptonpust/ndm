// Builds dist/chromium and dist/firefox from src/ (no dependencies, no bundler).
//   node build.mjs            both
//   node build.mjs chromium   one
import { cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const src = join(here, "src");

/** Firefox add-on id; must equal `FIREFOX_ID` in crates/ndm-cli/src/native_host/install.rs. */
export const FIREFOX_ID = "capture@ndm.dev";

export function manifestFor(target, base) {
  const m = structuredClone(base);
  if (target === "firefox") {
    delete m.key; // Firefox identifies the add-on by its id, not by a key
    m.background = { scripts: ["background.js"], type: "module" };
    m.browser_specific_settings = {
      gecko: { id: FIREFOX_ID, strict_min_version: "128.0", data_collection_permissions: { required: ["none"] } },
    };
  } else {
    m.minimum_chrome_version = "116";
  }
  return m;
}

export function build(target) {
  const out = join(here, "dist", target);
  rmSync(out, { recursive: true, force: true });
  mkdirSync(out, { recursive: true });
  cpSync(src, out, { recursive: true, filter: (p) => !p.endsWith("manifest.base.json") });
  cpSync(join(here, "../../LICENSE"), join(out, "LICENSE"));
  const base = JSON.parse(readFileSync(join(src, "manifest.base.json"), "utf8"));
  writeFileSync(join(out, "manifest.json"), JSON.stringify(manifestFor(target, base), null, 2) + "\n");
  return out;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const targets = process.argv[2] ? [process.argv[2]] : ["chromium", "firefox"];
  for (const t of targets) console.log(`${t}: ${build(t)}`);
}
