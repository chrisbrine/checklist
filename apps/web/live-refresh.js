import {host} from "./host.js";
import {Backoff, readEvents} from "./events.js";
import {AccessRequired, TemporaryReadFailure} from "./read.js";

/** Fixed window from the first frame. A continuous feed cannot postpone the flush. */
export const batchDelay = 150;
export const streamAway = "Live updates are temporarily unavailable. Retrying…";

export function pause(delay, signal) {
  return new Promise(resolve => {
    function finish() {
      clearTimeout(timer);
      signal.removeEventListener("abort", finish);
      resolve();
    }
    const timer = setTimeout(finish, delay);
    if (signal.aborted) finish();
    else signal.addEventListener("abort", finish, {once: true});
  });
}

// The desktop host renders its first snapshot before attaching the view to a window.
// Only the first attempt in each startup phase can run offscreen. Retries always wait.
export function startupWaiter(signal) {
  let preload = host().kind === "desktop";
  return () => {
    if (!preload) return waitForVisibleNetwork(signal);
    preload = false;
  };
}

// Startup can fail before a LiveConnection exists. Keep one cancellable waiter.
function waitForVisibleNetwork(signal) {
  const doc = globalThis.document, win = globalThis.window;
  const paused = () => doc?.hidden || win?.navigator?.onLine === false;
  if (signal.aborted || !paused()) return Promise.resolve();
  return new Promise(resolve => {
    function resume() {
      if (!signal.aborted && paused()) return;
      doc?.removeEventListener("visibilitychange", resume);
      win?.removeEventListener("online", resume);
      signal.removeEventListener("abort", resume);
      resolve();
    }
    doc?.addEventListener("visibilitychange", resume);
    win?.addEventListener("online", resume);
    signal.addEventListener("abort", resume);
    resume();
  });
}

/** One stream per visible workspace. Keep the last applied cursor through pauses and failures. */
export class LiveConnection {
  // A short gateway replay can reach the server and end before its reads
  // finish. Only an active stream can light the owner's connection indicator.
  reachable = false;
  isOpen = false;
  #reported;
  #stream = null;
  #lifetime = new AbortController();
  #offline = false;
  #hidden = false;

  constructor(workspace) {
    this.workspace = workspace;
    const {signal} = this.#lifetime;
    const doc = globalThis.document;
    // The isolated desktop probe must observe real changes even when its window is covered.
    const transport = host();
    const background = transport.kind === "desktop" && transport.capabilities?.capabilities?.includes("background_events") === true;
    this.#hidden = !background && Boolean(doc?.hidden);
    doc?.addEventListener?.("visibilitychange", () => {
      this.#hidden = !background && doc.hidden;
      if (this.#hidden) this.#disconnect();
      // main.js requests the visible read on return.
    }, {signal, capture: true});
    globalThis.window?.addEventListener?.("offline", () => {
      this.#offline = true;
      this.#disconnect();
    }, {signal});
    globalThis.window?.addEventListener?.("online", () => {
      if (!this.#offline) return;
      this.#offline = false;
      if (!this.suspended) workspace.recheck();
    }, {signal});
  }

  get suspended() { return this.#offline || this.#hidden; }

  refreshOwner() {
    const connected = this.isOpen && !this.workspace.readsPending;
    if (this.#reported === connected) return;
    this.#reported = connected;
    this.workspace.app.owner?.connected?.(connected);
  }

  #disconnect() {
    this.#stream?.abort();
    this.#stream = null;
    this.reachable = this.isOpen = false;
    this.refreshOwner();
  }

  stop() {
    this.#lifetime.abort();
    this.#disconnect();
  }

  resume() {
    if (this.#stream || this.workspace.frontier.applied === null || this.suspended) return;
    this.#stream = new AbortController();
    void this.#follow(this.#stream.signal);
  }

  async #follow(signal) {
    const {app, frontier} = this.workspace, backoff = new Backoff();
    while (!signal.aborted) {
      const started = performance.now();
      try {
        await app.session.protect(signal, () => readEvents(frontier.applied, signal, (frame, data) => {
          this.reachable = this.isOpen = frame.type !== "reset";
          const keep = this.workspace.receive(frame, data);
          // A normal change is not an interruption. Its read result will
          // update the indicator after reconciliation.
          if (!signal.aborted && frame.type !== "change") this.refreshOwner();
          return keep;
        }));
      } catch (error) {
        if (signal.aborted || error instanceof AccessRequired) return;
        this.reachable = false;
        if (error instanceof TemporaryReadFailure) app.status(streamAway, true);
      }
      if (signal.aborted) return;
      this.isOpen = false;
      this.refreshOwner();
      this.workspace.disconnected = true;
      // A ready frame followed by immediate EOF must not defeat exponential backoff.
      if (performance.now() - started >= 15000) backoff.reset();
      await pause(backoff.next(), signal);
    }
  }
}
