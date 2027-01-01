import {host} from "./host.js";
import {AccessRequired, TemporaryReadFailure, applicationFetch} from "./read.js";

const frameBytes = 8 * 1024;
// The native stream gets 45 s to detect silence and 2 s to reopen with its
// private cursor. Keep a separate fallback for a stalled desktop bridge.
const desktopIdleMilliseconds = 55000;
const cursorFormat = /^[A-Za-z0-9_-]{1,4096}$/;

export async function readEvents(cursor, signal, receive) {
  const transport = host();
  const idleMilliseconds = transport.kind === "desktop" ? desktopIdleMilliseconds : 35000;
  const idle = new AbortController();
  let timer;
  function heartbeat() {
    clearTimeout(timer);
    timer = setTimeout(() => idle.abort(), idleMilliseconds);
  }

  const headers = {Accept: "text/event-stream"};
  if (cursor !== null) headers["Last-Event-ID"] = cursor;
  heartbeat();
  try {
    const response = await transport.fetch("/v1/events", {
      headers, signal: AbortSignal.any([signal, idle.signal]),
      ...applicationFetch,
    });
    const type = response.headers.get("content-type")?.split(";", 1)[0].trim().toLowerCase();
    if (response.status === 401 || response.status === 403) {
      void response.body?.cancel().catch(() => {});
      signal.throwIfAborted();
      throw new AccessRequired();
    }
    if (!response.ok || type !== "text/event-stream" || !response.body) {
      await response.body?.cancel().catch(() => {});
      signal.throwIfAborted();
      idle.signal.throwIfAborted();
      if (response.status === 429 || response.status >= 500) throw new TemporaryReadFailure();
      if (response.status === 409 && cursor !== null) receive({type: "reset"});
      return;
    }
    await consumeEvents(response.body, (frame, data) => {
      signal.throwIfAborted();
      idle.signal.throwIfAborted();
      heartbeat();
      return !frame || receive(frame, data);
    });
    // Canceling a WebView subscription closes its reader like a clean EOF.
    idle.signal.throwIfAborted();
  } finally {
    clearTimeout(timer);
  }
}

async function consumeEvents(body, receive) {
  const reader = body.getReader();
  const decoder = new TextDecoder("utf-8", {fatal: true});
  const buffer = new Uint8Array(frameBytes);
  let length = 0;
  let line = 0;
  try {
    while (true) {
      const {done, value} = await reader.read();
      if (done) return;
      for (const byte of value) {
        if (length === buffer.length) throw new Error("Event exceeds byte limit");
        buffer[length++] = byte;
        if (byte !== 10) continue;
        const blank = length - line === 1 || (length - line === 2 && buffer[line] === 13);
        line = length;
        if (!blank) continue;
        const [frame, data] = eventFields(decoder.decode(buffer.subarray(0, length)));
        length = 0;
        line = 0;
        if (!receive(frame, data)) return;
      }
    }
  } finally {
    try { await reader.cancel(); } catch { /* The stream may already be closed or aborted. */ }
    reader.releaseLock();
  }
}

function eventFields(text) {
  let type;
  let cursor;
  const data = [];
  for (const line of text.split(/\r?\n/)) {
    if (line.startsWith("event:")) type = line.slice(6).replace(/^ /, "");
    if (line.startsWith("id:")) cursor = line.slice(3).replace(/^ /, "");
    if (line.startsWith("data:")) data.push(line.slice(5).replace(/^ /, ""));
  }
  if (type === "reset") return [{type}, null];
  if (!["ready", "change", "checkpoint"].includes(type)) return [null, null];
  if (!cursorFormat.test(cursor ?? "")) throw new Error("Invalid event cursor");
  return [{type, cursor}, data.length ? data.join("\n") : null];
}

export const minimumDelay = 1000;
const maximumDelay = 10000;

/** Bounded exponential backoff between one and ten seconds. */
export class Backoff {
  delay = minimumDelay;

  next() {
    const current = this.delay;
    this.delay = Math.min(this.delay * 2, maximumDelay);
    return current;
  }

  reset() { this.delay = minimumDelay; }
}

const expansions = {
  tickets: ["tickets", "triages", "epics"],
  triages: ["triages", "tickets"],
  epics: ["epics", "tickets"],
  projects: ["projects", "policy"],
  history: ["history"],
};

/** Projection classes a decoded change invalidates, including dependent Triage/Epic headers. */
export function changeClasses(change) {
  const classes = new Set();
  for (const projection of [change.projection, ...(change.projections ?? [])]) {
    for (const value of expansions[projection] ?? [projection]) classes.add(value);
  }
  return classes;
}
