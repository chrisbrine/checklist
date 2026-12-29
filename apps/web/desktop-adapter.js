/*
 * Shared cross-platform desktop WebView adapter for Checklist.
 *
 * Bridges apps/web to the native desktop host over protocol v1 across all three host transports:
 *   1. wry unified IPC (`window.ipc.postMessage`, macOS WKWebView / Windows WebView2 / Linux WebKitGTK)
 *   2. Legacy macOS WKWebView Promise handler (`window.webkit.messageHandlers.desktop.postMessage`)
 *   3. Raw Windows WebView2 host (`window.chrome.webview.postMessage` + `"message"` listener)
 */
import {isOwnerCommandMethod, useHost as defaultUseHost} from "./host.js";

export const PROTOCOL_VERSION = "1";
const queryNameFormat = /^[a-z][a-z0-9_]{0,127}$/;
const validEventTypes = new Set(["change", "heartbeat", "reset"]);
const validModifiers = new Set(["⌘", "Ctrl"]);
const encoder = new TextEncoder();
const uploadPutFormat = /^\/v1\/web\/projects\/p1_(?:[0-9a-f]{2})+\/uploads\/[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const httpWritePatterns = [
  /^\/v1\/projects\/[^/?\\]+\/uploads(?:\/[^/?\\]+\/(?:commit|reissue))?$/,
  /^\/v1\/integrations\/(?:credentials\/stage|app-flow\/start)$/,
  /^\/v1\/auth\/(?:owner|machines)\/enrollments$/,
  /^\/v1\/auth\/issuers\/[^/?\\]+\/(?:revoke|key-approvals|host|grants)$/,
  /^\/v1\/auth\/computers\/[^/?\\]+\/rename$/,
  /^\/v1\/auth\/container-workspaces\/[^/?\\]+\/revoke$/,
  /^\/v1\/auth\/project-grants\/[^/?\\]+\/[^/?\\]+\/revoke$/,
];

/** Format a desktop change frame into the gateway SSE JSON shape expected by checklist-web-core. */
export function formatChangePayload(frame) {
  const {project, classes, kind, id} = frame;
  const body = {project_id: project, projection: classes[0]};
  if (classes.length > 1) body.projections = classes;
  if ((kind === "task" || kind === "ticket") && classes.includes("tickets") &&
      typeof id === "string" && id && id !== "*" && !/[,\p{Cc}]/u.test(id) &&
      encoder.encode(id).length <= 512) body.tickets = [{id}];
  return body;
}

/** Detect which native desktop IPC binding is exposed on `scope`. */
export function detectHostTransport(scope = globalThis) {
  if (typeof scope?.ipc?.postMessage === "function") return "wry";
  if (typeof scope?.webkit?.messageHandlers?.desktop?.postMessage === "function") return "webkit";
  if (typeof scope?.chrome?.webview?.postMessage === "function") return "webview2";
  return null;
}

/** Resolve display shortcut modifier (`"⌘"` on macOS, `"Ctrl"` on Windows/Linux). */
export function resolvePlatformModifier(options = {}, capabilities = null, scope = globalThis) {
  if (validModifiers.has(options.modifier)) return options.modifier;
  if (validModifiers.has(capabilities?.modifier)) return capabilities.modifier;
  const platform = String(scope?.navigator?.userAgentData?.platform ?? scope?.navigator?.platform ?? "");
  return /mac|iphone|ipad/i.test(platform) ? "⌘" : "Ctrl";
}

async function toUint8Array(body) {
  if (body == null) return new Uint8Array(0);
  if (typeof body === "string") return encoder.encode(body);
  if (body instanceof Uint8Array) return body;
  if (ArrayBuffer.isView(body)) return new Uint8Array(body.buffer, body.byteOffset, body.byteLength);
  if (body instanceof ArrayBuffer) return new Uint8Array(body);
  if (typeof body?.arrayBuffer === "function") return new Uint8Array(await body.arrayBuffer());
  throw new TypeError("Unsupported upload body");
}

/** Encode UTF-8 strings, TypedArrays, ArrayBuffers, or Blobs/Files to standard base64. */
export async function encodeBytesBase64(body) {
  const bytes = await toUint8Array(body);
  const parts = [];
  for (let offset = 0; offset < bytes.length; offset += 0x8000) {
    parts.push(String.fromCharCode(...bytes.subarray(offset, offset + 0x8000)));
  }
  return btoa(parts.join(""));
}

function parseIncoming(raw) {
  if (raw && typeof raw === "object") return raw;
  if (typeof raw !== "string") return null;
  try {
    const parsed = JSON.parse(raw);
    return parsed && typeof parsed === "object" ? parsed : null;
  } catch { return null; }
}

function createCorrelatedChannel(view, post, subscribe) {
  const pending = new Map();
  let disposed = false;
  const reply = raw => {
    const env = parseIncoming(raw);
    if (!env || env.view !== view || env.version !== PROTOCOL_VERSION || typeof env.number !== "string") return false;
    const entry = pending.get(env.number);
    if (!entry) return false;
    pending.delete(env.number);
    if (typeof env.error === "string" || env.ok === false) {
      entry.reject(new Error(typeof env.error === "string" && env.error ? env.error : "Request refused"));
    } else entry.resolve(env);
    return true;
  };
  const cleanup = subscribe ? subscribe(reply) : null;
  const send = message => {
    if (disposed) return Promise.reject(new Error("Page closed"));
    return new Promise((resolve, reject) => {
      pending.set(message.number, {resolve, reject});
      try { post(message); } catch (error) { pending.delete(message.number); reject(error); }
    });
  };
  const dispose = () => {
    if (disposed) return;
    disposed = true;
    cleanup?.();
    for (const {reject} of pending.values()) reject(new Error("Page closed"));
    pending.clear();
  };
  return {send, reply, dispose};
}

function createWryTransport(scope, view) {
  const ipc = scope?.ipc;
  if (typeof ipc?.postMessage !== "function") throw new Error("Missing wry IPC transport");
  const channel = createCorrelatedChannel(view, message => ipc.postMessage(JSON.stringify(message)), reply => {
    if (typeof scope?.addEventListener !== "function") return null;
    const onReply = event => { reply(event?.detail); };
    scope.addEventListener("checklistDesktopReply", onReply);
    return () => scope.removeEventListener?.("checklistDesktopReply", onReply);
  });
  return {kind: "wry", ...channel};
}

function createWebView2Transport(scope, view, onEvent) {
  const webview = scope?.chrome?.webview;
  if (typeof webview?.postMessage !== "function") throw new Error("Missing WebView2 transport");
  const channel = createCorrelatedChannel(view, message => webview.postMessage(message), reply => {
    if (typeof webview.addEventListener !== "function") return null;
    const onMessage = event => {
      const payload = parseIncoming(event?.data);
      if (!payload || payload.view !== view) return;
      if (typeof payload.number === "string") reply(payload);
      else if (validEventTypes.has(payload.type)) onEvent?.(payload);
    };
    webview.addEventListener("message", onMessage);
    return () => webview.removeEventListener?.("message", onMessage);
  });
  return {kind: "webview2", ...channel};
}

function createWebKitTransport(scope) {
  const handler = scope?.webkit?.messageHandlers?.desktop;
  if (typeof handler?.postMessage !== "function") throw new Error("Missing WebKit desktop transport");
  return {kind: "webkit", send: message => Promise.resolve(handler.postMessage(message)), reply: () => false, dispose: () => {}};
}

/** Build a normalized `{kind, send, reply, dispose}` transport over custom, wry, WebKit, or WebView2 IPC. */
export function createHostTransport({scope = globalThis, view, transport = null, transportKind = null, onEvent = null} = {}) {
  if (typeof transport === "function") {
    return {kind: transportKind ?? "custom", send: message => Promise.resolve(transport(message)), reply: () => false, dispose: () => {}};
  }
  const kind = transportKind ?? detectHostTransport(scope);
  if (kind === "wry") return createWryTransport(scope, view);
  if (kind === "webkit") return createWebKitTransport(scope);
  if (kind === "webview2") return createWebView2Transport(scope, view, onEvent);
  throw new Error("Unsupported desktop host transport");
}

function validateCapabilities(capabilities, readOnly) {
  if (!capabilities || typeof capabilities !== "object" || !Array.isArray(capabilities.actions)) throw new Error("Wrong host");
  const allowedChrome = readOnly ? capabilities.chrome === "host" : (capabilities.chrome === "host" || capabilities.chrome === "app");
  if (!allowedChrome || !capabilities.start || typeof capabilities.start !== "object") throw new Error("Wrong host");
  if (readOnly && capabilities.actions.length > 0) throw new Error("Wrong host");
  if (!capabilities.actions.every(action => action === "*" || isOwnerCommandMethod(action))) throw new Error("Wrong host");
}

function freezeCapabilities(raw, readOnly) {
  const actions = Object.freeze(readOnly ? [] : [...raw.actions]);
  const copy = {...raw, actions, start: Object.freeze({...raw.start})};
  if (Array.isArray(raw.capabilities)) copy.capabilities = Object.freeze([...raw.capabilities]);
  if (Array.isArray(raw.requests)) copy.requests = Object.freeze([...raw.requests]);
  return {frozen: Object.freeze(copy), actions};
}

function allowsAction(actions, method) {
  return isOwnerCommandMethod(method) && (actions.includes("*") || actions.includes(method));
}

function toResponse(result) {
  const headers = {"Content-Type": result.type ?? "application/json"};
  if (result.etag) headers.ETag = result.etag;
  return new Response(result.body ?? null, {status: result.status, headers});
}

function validEventFrame(frame, view) {
  if (!frame || frame.view !== view) return false;
  if (!validEventTypes.has(frame.type) || !Number.isSafeInteger(frame.sequence) || frame.sequence < 0) return false;
  if (frame.type !== "change") return true;
  return typeof frame.project === "string" && Array.isArray(frame.classes) && frame.classes.length > 0;
}

function dispatchChangeEvent(scope, frame) {
  if (typeof scope?.dispatchEvent === "function" && typeof CustomEvent === "function") {
    scope.dispatchEvent(new CustomEvent("checklistChange", {detail: Object.freeze({...frame})}));
  }
}

function createEventStream(scope, view, request) {
  let stream = null;
  let generation = 0;
  const closeStream = notify => {
    if (!stream) return;
    const previous = stream;
    stream = null;
    try { previous.close(); } catch { /* Already cancelled by the reader. */ }
    if (notify) void request("unsubscribe").catch(() => {});
  };
  const event = raw => {
    const frame = parseIncoming(raw);
    if (!stream || !validEventFrame(frame, view)) return false;
    const payload = frame.type === "change"
      ? (dispatchChangeEvent(scope, frame), `data: ${JSON.stringify(formatChangePayload(frame))}\n`)
      : "";
    stream.enqueue(encoder.encode(`event: ${frame.type}\nid: view_${frame.sequence}\n${payload}\n`));
    return true;
  };
  const open = async ({headers, signal} = {}) => {
    signal?.throwIfAborted();
    closeStream(false);
    const epoch = ++generation;
    const stop = () => { if (generation === epoch && stream) closeStream(true); };
    const body = new ReadableStream({start(controller) { stream = controller; }, cancel: stop});
    signal?.addEventListener("abort", stop, {once: true});
    const after = new Headers(headers).get("Last-Event-ID") ?? "view_0";
    try {
      await request("subscribe", {after});
      if (signal?.aborted) { stop(); signal.throwIfAborted(); }
    } catch (error) {
      if (generation === epoch) closeStream(false);
      signal?.removeEventListener?.("abort", stop);
      throw error;
    }
    return new Response(body, {headers: {"Content-Type": "text/event-stream"}});
  };
  return {event, open, close: () => closeStream(false)};
}

function createPortBridge(scope, capabilities, modifier, request) {
  const allowed = Array.isArray(capabilities.requests) ? capabilities.requests : [];
  const portRequest = async (kind, args = {}) => {
    if (kind !== "place" && !allowed.includes(kind)) throw new Error("Unknown request");
    const fields = {};
    for (const [name, value] of Object.entries(args)) {
      if (value !== null && typeof value !== "string") throw new Error("Invalid field");
      fields[name] = value ?? "";
    }
    return request(kind, fields);
  };
  const caps = Array.isArray(capabilities.capabilities) ? capabilities.capabilities : [];
  Object.defineProperty(scope, "__checklistHost", {
    enumerable: true,
    value: Object.freeze({
      version: 1, modifier, place: capabilities.place, request: portRequest,
      capabilities: Object.freeze([...new Set(["chrome", "place", ...caps])]),
    }),
  });
}

function parseCommandPath(path) {
  if (typeof path !== "string") return null;
  const parts = path.split("/");
  return parts.length === 4 && parts[0] === "" && parts[1] === "v1" && parts[2] === "commands" ? parts[3] : null;
}

function dispatchWriteFetch(path, options, getActions, write) {
  if (!getActions().length) throw new Error("Read only");
  const method = (options.method ?? "GET") === "POST" ? parseCommandPath(path) : null;
  if (!method) throw new Error("Read only");
  const parsed = typeof options.body === "string" ? JSON.parse(options.body) : (options.body ?? {});
  return write({
    method, projectId: parsed.project_id ?? null, args: parsed.args ?? {},
    commandId: parsed.command_id ?? "", signal: options.signal,
  });
}

function validProtocolReply(reply, view, id) {
  return Boolean(reply && typeof reply === "object" && reply.view === view && reply.number === id && reply.version === PROTOCOL_VERSION);
}

function finishDesktopOpen(options, scope, host, capabilities, request) {
  host.capabilities = capabilities;
  host.request = request;
  host.forgot = after => request("forgot", {after}).catch(() => {});
  Object.freeze(host);
  if (capabilities.start?.surface === "overview") {
    const loadRead = options.loadRead ?? (() => import("./read.js"));
    void loadRead().then(module => module?.loadWebCore?.()).catch(() => {});
  }
  const modifier = resolvePlatformModifier(options, capabilities, scope);
  if (typeof options.configure === "function") options.configure({capabilities, request, host, modifier});
  else createPortBridge(scope, capabilities, modifier, request);
  const nav = new URLSearchParams(Object.entries(capabilities.start).sort());
  scope.history?.replaceState?.(null, "", `#${nav}`);
}

function requireWritableActions(getActions, wildcardOnly, unsupportedMessage) {
  const actions = getActions();
  if (!actions.length) throw new Error("Read only");
  if (wildcardOnly && !actions.includes("*")) throw new Error(unsupportedMessage);
  return actions;
}

function createDesktopHost(request, stream, getActions) {
  const write = async ({method, projectId, args, commandId, signal}) => {
    signal?.throwIfAborted();
    const actions = requireWritableActions(getActions, false, "");
    if (!allowsAction(actions, method)) throw new Error("Unsupported Checklist owner command");
    const result = await request("command", {method, project_id: projectId ?? "", command_id: commandId ?? "", body: JSON.stringify(args ?? {})});
    signal?.throwIfAborted();
    return toResponse(result);
  };

  const httpWrite = async ({path, projectId, args, commandId, signal}) => {
    signal?.throwIfAborted();
    requireWritableActions(getActions, true, "Unsupported Checklist owner write route");
    if (typeof path !== "string" || !httpWritePatterns.some(pattern => pattern.test(path))) {
      throw new Error("Unsupported Checklist owner write route");
    }
    const result = await request("httpWrite", {path, project_id: projectId ?? "", command_id: commandId ?? "", body: JSON.stringify(args ?? {})});
    signal?.throwIfAborted();
    return toResponse(result);
  };

  const uploadBytes = async ({path, uploadToken, body, contentType = "application/octet-stream", signal}) => {
    signal?.throwIfAborted();
    requireWritableActions(getActions, true, "Unsupported Checklist upload target");
    if (typeof path !== "string" || !uploadPutFormat.test(path) || typeof uploadToken !== "string" || !uploadToken) {
      throw new Error("Unsupported Checklist upload target");
    }
    const bytesBase64 = await encodeBytesBase64(body);
    signal?.throwIfAborted();
    const result = await request("uploadBytes", {path, upload_token: uploadToken, content_type: contentType, bytes_base64: bytesBase64});
    signal?.throwIfAborted();
    return toResponse(result);
  };

  const desktopFetch = async (path, options = {}) => {
    options.signal?.throwIfAborted();
    if ((options.method ?? "GET") !== "GET" || options.body != null) return dispatchWriteFetch(path, options, getActions, write);
    if (path === "/v1/events") return stream.open(options);
    const validator = new Headers(options.headers).get("If-None-Match") ?? "";
    const result = await request("read", {path, validator});
    options.signal?.throwIfAborted();
    return toResponse(result);
  };

  return {
    kind: "desktop",
    openSession: async () => null,
    decodeReceipt: (core, text, scope) => JSON.parse(core.decodeCommandReceipt(text, JSON.stringify(scope))),
    fetch: desktopFetch, write, httpWrite, uploadBytes,
    ownerQuery(name, params, signal) {
      if (typeof name !== "string" || !queryNameFormat.test(name)) throw new Error("Unsupported Checklist owner query");
      const search = params ? new URLSearchParams(params).toString() : "";
      const base = ["", "v1", "queries", encodeURIComponent(name)].join("/");
      return desktopFetch(search ? `${base}?${search}` : base, {method: "GET", signal});
    },
  };
}

/** Install the desktop host transport on `host.js` and complete the protocol v1 `open` handshake. */
export async function installDesktopAdapter(options) {
  const opts = options ?? {};
  const {view, scope = globalThis, readOnly = false, useHost = defaultUseHost, throwOnError = false} = opts;
  if (typeof view !== "string" || !view) throw new Error("Missing desktop view identifier");
  let number = 0;
  let opened = null;
  let allowedActions = Object.freeze([]);
  let closed = false;
  let stream = null;
  const channel = createHostTransport({...opts, scope, view, onEvent: frame => stream?.event(frame)});

  async function request(operation, fields = {}) {
    if (closed) throw new Error("Page closed");
    const id = String(++number);
    const reply = await channel.send({operation, version: PROTOCOL_VERSION, view, number: id, ...fields});
    if (!validProtocolReply(reply, view, id)) throw new Error("Page changed");
    return reply;
  }

  stream = createEventStream(scope, view, request);
  const close = () => { if (!closed) { closed = true; stream.close(); channel.dispose(); } };
  const desktop = Object.freeze({
    event: stream.event, reply: channel.reply, request, close, transportKind: channel.kind,
    get capabilities() { return opened; },
  });
  Object.defineProperty(scope, "checklistDesktop", {enumerable: true, value: desktop});

  try {
    const host = useHost(createDesktopHost(request, stream, () => (readOnly ? [] : allowedActions)));
    const capabilities = await request("open");
    validateCapabilities(capabilities, readOnly);
    const sealed = freezeCapabilities(capabilities, readOnly);
    opened = sealed.frozen;
    allowedActions = sealed.actions;
    finishDesktopOpen(opts, scope, host, opened, request);
    return {host, desktop, close};
  } catch (error) {
    void request("failed").catch(() => {});
    close();
    if (throwOnError) throw error;
    return null;
  }
}
