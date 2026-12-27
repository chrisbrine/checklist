/*
 * Transport adapters for the single Checklist frontend.
 *
 * WebHost serves the private Nalgrove browser site: same-origin fetch with the host-only session cookie, the
 * page-memory CSRF token on owner writes, and `/v1/events` SSE. MacHost serves the WKWebView shell: every read,
 * write and event stream crosses the typed `checklist` message handler to native ChecklistTransport, which keeps
 * owner credentials and device signing out of JavaScript. Both return standard `Response` objects, so the
 * shared refusal handling in read.js and events.js applies to either host unchanged.
 */

const csrfFormat = /^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$/;
const writeHeaders = {"Content-Type": "application/json"};
export const writeMethods = new Set(["human_request_answer", "human_request_snooze", "human_request_cancel", "message_send"]);

/** The fetch options every application request uses on the browser site. */
export const applicationFetch = {
  mode: "cors", credentials: "same-origin", cache: "no-store", redirect: "error",
};

function commandPath(method) {
  if (!writeMethods.has(method)) throw new Error("Unsupported Checklist owner command");
  return `/v1/commands/${method}`;
}

/** The private browser site behind Authelia and the Checklist web gateway. */
export class WebHost {
  kind = "web";

  /** Same-origin fetch; looked up per call so the page and tests see the current global. */
  fetch(path, init) {
    return globalThis.fetch(path, init);
  }

  /** Validate `/v1/web/session` and return its CSRF token for page memory only. */
  async openSession(readSession) {
    const session = JSON.parse(await readSession());
    const csrf = session?.data?.csrf_token;
    if (typeof csrf !== "string" || !csrfFormat.test(csrf)) throw new Error("Invalid Checklist session");
    return csrf;
  }

  /** The gateway's browser receipt, checked by the WebAssembly decoder against the exact command scope. */
  decodeReceipt(core, text, scope) {
    return JSON.parse(core.decodeCommandReceipt(text, JSON.stringify(scope)));
  }

  /** POST one owner command with the exact gateway contract: JSON, CSRF header, no redirects. */
  write({method, projectId, args, commandId, csrf, signal}) {
    if (typeof csrf !== "string" || !csrfFormat.test(csrf)) throw new Error("Checklist session is not ready");
    return this.fetch(commandPath(method), {
      ...applicationFetch,
      method: "POST",
      headers: {...writeHeaders, "X-Checklist-CSRF": csrf},
      body: JSON.stringify({project_id: projectId, args, command_id: commandId}),
      signal,
    });
  }
}

function bridgeResponse(reply) {
  if (reply?.error || !Number.isInteger(reply?.status) || reply.status < 200 || reply.status > 599) {
    throw new TypeError("The Checklist app could not complete this request");
  }
  const empty = reply.status === 204 || reply.status === 304 || typeof reply.body !== "string";
  const headers = reply.contentType ? {"Content-Type": reply.contentType} : {};
  return new Response(empty ? null : reply.body, {status: reply.status, headers});
}

function sseFrame(frame) {
  const lines = [`event: ${frame.type}`];
  if (frame.cursor) lines.push(`id: ${frame.cursor}`);
  if (typeof frame.data === "string") lines.push(...frame.data.split("\n").map(line => `data: ${line}`));
  return new TextEncoder().encode(`${lines.join("\n")}\n\n`);
}

/** The macOS WKWebView shell. Native code answers through `__checklistMacBridge.deliver(message)`. */
export class MacHost {
  kind = "mac";
  #port;
  #pending = new Map();
  #streams = new Map();
  #next = 0;

  constructor(port = globalThis.window?.webkit?.messageHandlers?.checklist, scope = globalThis) {
    if (typeof port?.postMessage !== "function") throw new Error("Checklist app bridge is unavailable");
    this.#port = port;
    scope.__checklistMacBridge = Object.freeze({deliver: message => this.deliver(message)});
  }

  #id() {
    this.#next += 1;
    return `m${this.#next}`;
  }

  /** Post one typed request; resolve with native's reply or reject when `signal` aborts first. */
  #send(request, signal) {
    signal?.throwIfAborted();
    const id = this.#id();
    return new Promise((resolve, reject) => {
      const abort = () => {
        this.#pending.delete(id);
        reject(signal.reason);
      };
      signal?.addEventListener("abort", abort, {once: true});
      this.#pending.set(id, reply => {
        signal?.removeEventListener("abort", abort);
        resolve(reply);
      });
      this.#port.postMessage({...request, id});
    });
  }

  /** Native delivery: a reply settles its request; an event frame or end belongs to an open stream. */
  deliver(message) {
    if (!message || typeof message.id !== "string") return false;
    if (message.kind === "event" || message.kind === "eventsEnd") return this.#stream(message);
    const settle = this.#pending.get(message.id);
    this.#pending.delete(message.id);
    settle?.(message);
    return Boolean(settle);
  }

  #stream(message) {
    const controller = this.#streams.get(message.id);
    if (!controller) return false;
    if (message.kind === "eventsEnd") {
      this.#streams.delete(message.id);
      controller.close();
      return true;
    }
    controller.enqueue(sseFrame(message.frame ?? {}));
    return true;
  }

  async fetch(path, init = {}) {
    if (new URL(path, "https://checklist.invalid").pathname === "/v1/events") return this.#events(init);
    // Workspace reads (/v1/workspace/{activity,overview,overview/summary}, view=work/info) pass through unchanged.
    return bridgeResponse(await this.#send({kind: "read", path}, init.signal));
  }

  /** Native owns the session; there is no browser cookie or CSRF token in the shell. */
  async openSession(_readSession, signal) {
    const reply = await this.#send({kind: "bootstrap"}, signal);
    if (reply?.status !== 200) throw new Error("The Checklist app is not connected");
    return null;
  }

  /**
   * Native ChecklistTransport has already verified the owner-device receipt; the bridge translates it into the
   * shared envelope with `proof_kind: "owner_device"`. Accept only that exact shape for this command's scope.
   */
  decodeReceipt(_core, text, scope) {
    const receipt = JSON.parse(text);
    const fields = Object.keys(receipt ?? {}).sort().join();
    if (fields !== "command_id,proof_kind,result,status" || receipt.status !== "succeeded" || receipt.proof_kind !== "owner_device"
      || receipt.command_id !== scope.command_id || receipt.result?.project_id !== scope.project_id) {
      throw new Error("Invalid Checklist owner receipt");
    }
    return receipt;
  }

  /**
   * Once posted, native may already be running or have committed the command, so a lost reply, timeout or
   * abort is an unconfirmed outcome (a network-style TypeError), never a cancellation. The page keeps the
   * command ID, and native answers its exact retry from the running command or the recorded receipt.
   */
  async write({method, projectId, args, commandId, signal}) {
    commandPath(method);
    signal?.throwIfAborted();
    const request = {kind: "write", method, project_id: projectId, args, command_id: commandId};
    let reply;
    try {
      reply = await this.#send(request, signal);
    } catch (error) {
      throw new TypeError("The Checklist app did not confirm this change", {cause: error});
    }
    return bridgeResponse(reply);
  }

  /** An SSE-shaped body fed by frames that native pushes for this stream until it ends or aborts. */
  async #events({headers = {}, signal}) {
    const cursor = headers["Last-Event-ID"] ?? null;
    const reply = await this.#send({kind: "eventsStart", cursor}, signal);
    if (reply?.status !== 200) return bridgeResponse(reply);
    const stream = reply.id;
    const body = new ReadableStream({
      start: controller => {
        this.#streams.set(stream, controller);
        signal?.addEventListener("abort", () => this.#stop(stream, signal.reason), {once: true});
      },
      cancel: () => this.#stop(stream, null),
    });
    return new Response(body, {status: 200, headers: {"Content-Type": "text/event-stream"}});
  }

  #stop(stream, reason) {
    const controller = this.#streams.get(stream);
    if (!controller) return;
    this.#streams.delete(stream);
    this.#port.postMessage({id: this.#id(), kind: "eventsStop", stream});
    if (reason) controller.error(reason);
  }
}

/** The MacHost inside the WKWebView shell, otherwise the browser WebHost. */
export function createHost(scope = globalThis) {
  const port = scope.window?.webkit?.messageHandlers?.checklist;
  return port ? new MacHost(port, scope) : new WebHost();
}

let active = null;

/** The page's transport, created on first use. */
export function host() {
  active ??= createHost();
  return active;
}

/** Replace the page's transport, for tests and the shell's startup. */
export function useHost(next) {
  active = next;
  return next;
}
