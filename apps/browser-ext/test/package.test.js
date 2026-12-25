// The built extension: manifests, permissions, host id agreement with the Rust side, host.js error paths.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import { createHash } from "node:crypto";

import { FIREFOX_ID, manifestFor } from "../build.mjs";
import { HOST_NAME } from "../src/lib/logic.js";

const here = dirname(fileURLToPath(import.meta.url));
const base = JSON.parse(readFileSync(join(here, "../src/manifest.base.json"), "utf8"));
const rust = readFileSync(join(here, "../../../crates/ndm-cli/src/native_host/install.rs"), "utf8");
const rustConst = (name) => new RegExp(`pub const ${name}: &str = "([^"]+)"`).exec(rust)?.[1];

test("the host name, dev extension id and Firefox id agree with the Rust installer", () => {
  assert.equal(rustConst("HOST_NAME"), HOST_NAME);
  assert.equal(rustConst("FIREFOX_ID"), FIREFOX_ID);
  const der = Buffer.from(base.key, "base64");
  const id = [...createHash("sha256").update(der).digest("hex").slice(0, 32)]
    .map((c) => String.fromCharCode(97 + parseInt(c, 16)))
    .join("");
  assert.equal(rustConst("CHROME_DEV_ID"), id);
});

test("permissions stay minimal and cookies are optional", () => {
  assert.deepEqual([...base.permissions].sort(), ["activeTab", "contextMenus", "downloads", "nativeMessaging", "storage"]);
  assert.deepEqual(base.optional_permissions, ["cookies", "webRequest"], "asked for only from a click");
  assert.equal(base.host_permissions, undefined, "no access to any site at install time");
  assert.deepEqual(base.optional_host_permissions, ["http://*/*", "https://*/*"]);
  assert.equal(base.content_scripts, undefined);
});

test("per-browser manifests", () => {
  const c = manifestFor("chromium", base);
  assert.equal(c.background.service_worker, "background.js");
  assert.ok(c.key);
  const f = manifestFor("firefox", base);
  assert.deepEqual(f.background.scripts, ["background.js"]);
  assert.equal(f.background.service_worker, undefined);
  assert.equal(f.key, undefined);
  assert.equal(f.browser_specific_settings.gecko.id, FIREFOX_ID);
  assert.equal(base.background.service_worker, "background.js", "the base is not modified");
});

test("host errors: a missing host is recognised and one request never hangs", async () => {
  globalThis.chrome = {
    runtime: {
      sendNativeMessage: async () => {
        throw new Error("Specified native messaging host not found.");
      },
    },
  };
  const { sendOnce } = await import("../src/lib/host.js");
  await assert.rejects(sendOnce({ type: "hello" }), { code: "host_missing" });
  globalThis.chrome.runtime.sendNativeMessage = async (_name, msg) => ({ id: msg.id, ok: false, error: { code: "daemon_unavailable", message: "NDM isn't running and couldn't be started." } });
  await assert.rejects(sendOnce({ type: "list" }), { code: "daemon_unavailable", message: /isn't running/ });
  globalThis.chrome.runtime.sendNativeMessage = async (_name, msg) => ({ id: msg.id, ok: true, type: "list", jobs: [] });
  assert.deepEqual((await sendOnce({ type: "list" })).jobs, []);
  globalThis.chrome.runtime.sendNativeMessage = () => new Promise(() => {});
  await assert.rejects(sendOnce({ type: "list" }, 20), { code: "timeout" });
});
