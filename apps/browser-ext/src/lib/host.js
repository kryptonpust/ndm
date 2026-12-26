// Talking to `ndm native-host` (native messaging). Works in Chromium and Firefox.

import { HOST_NAME, PROTOCOL, browserKey, classifyHostError } from "./logic.js";

export const api = globalThis.browser ?? globalThis.chrome;

/** An error with a code the UI can switch on (`host_missing`, `daemon_unavailable`, ...). */
export class HostError extends Error {
  constructor(code, message) {
    super(message);
    this.code = code;
  }
}

function fromReply(reply) {
  const e = reply?.error ?? {};
  return new HostError(e.code ?? "host_error", e.message ?? "NDM did not answer.");
}

function fromBrowser(err) {
  const text = err?.message ?? String(err ?? "");
  const code = classifyHostError(text);
  return new HostError(code, text);
}

let nextId = 1;
export function newId() {
  nextId = (nextId % 1_000_000_000) + 1;
  return nextId;
}

/** One request, one answer: the browser starts the host, sends, and closes it again. */
export async function sendOnce(msg, timeoutMs = 30000) {
  let timer;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new HostError("timeout", "NDM took too long to answer.")), timeoutMs);
  });
  try {
    const reply = await Promise.race([api.runtime.sendNativeMessage(HOST_NAME, { id: newId(), ...msg }), timeout]);
    if (!reply) throw new HostError("host_exited", "The NDM helper closed without answering.");
    if (reply.ok === false) throw fromReply(reply);
    return reply;
  } catch (e) {
    throw e instanceof HostError ? e : fromBrowser(e);
  } finally {
    clearTimeout(timer);
  }
}

/** A long-lived connection (the popup): requests with answers, and pushed events. */
export class HostPort {
  constructor({ onEvent, onClose }) {
    this.pending = new Map();
    this.onEvent = onEvent;
    this.onClose = onClose;
    this.closed = false;
    this.port = api.runtime.connectNative(HOST_NAME);
    this.port.onMessage.addListener((m) => this.#message(m));
    this.port.onDisconnect.addListener((p) => {
      const text = p?.error?.message ?? api.runtime.lastError?.message ?? "";
      this.#closed(text);
    });
  }

  #message(m) {
    if (m && m.type === "event") return this.onEvent?.(m);
    const slot = this.pending.get(m?.id);
    if (!slot) return;
    this.pending.delete(m.id);
    if (m.ok === false) slot.reject(fromReply(m));
    else slot.resolve(m);
  }

  #closed(text) {
    if (this.closed) return;
    this.closed = true;
    const err = fromBrowser(text || "disconnected");
    for (const slot of this.pending.values()) slot.reject(err);
    this.pending.clear();
    this.onClose?.(err);
  }

  request(msg, timeoutMs = 30000) {
    if (this.closed) return Promise.reject(new HostError("host_exited", "The NDM helper is not running."));
    const id = newId();
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new HostError("timeout", "NDM took too long to answer."));
      }, timeoutMs);
      this.pending.set(id, {
        resolve: (v) => (clearTimeout(timer), resolve(v)),
        reject: (e) => (clearTimeout(timer), reject(e)),
      });
      try {
        this.port.postMessage({ id, ...msg });
      } catch (e) {
        this.pending.delete(id);
        clearTimeout(timer);
        reject(fromBrowser(e));
      }
    });
  }

  close() {
    this.closed = true;
    try {
      this.port.disconnect();
    } catch {
      /* already gone */
    }
  }
}

/** Handshake: is the host new enough, and does it reach the daemon? */
export async function hello(call) {
  const r = await call({ type: "hello", browser: browserKey() });
  if (r.protocol !== PROTOCOL) {
    throw new HostError(
      "host_version",
      "The NDM helper and this extension don't match. Update NDM, then reload the extension.",
    );
  }
  if (r.daemon && r.daemon.ok === false) throw new HostError(r.daemon.code ?? "daemon_unavailable", r.daemon.message);
  return r;
}

/** Tell NDM that the extension is there, so its Settings can say so. Nobody waits for the answer. */
export function sayHere() {
  sendOnce({ type: "here", browser: browserKey() }).catch(() => {});
}
