import {applicationFetch, host} from "./host.js";

export {applicationFetch};

export const deadlineMilliseconds = 15000;
const pageBytes = 4 * 1024 * 1024;
const errorBytes = 64 * 1024;
const corePaths = new Set(["/v1/web/session", "/v1/workspace/bootstrap", "/v1/projects", "/v1/events"]);

export class AccessRequired extends Error {}
export class CapabilityRefused extends Error {}
export class CursorReset extends Error {}
export class TemporaryReadFailure extends Error {}
export class ReadRefused extends Error {
  constructor(status, code) {
    super(code ? `Checklist refused the read (${code})` : `Checklist refused the read (${status})`);
    this.status = status;
    this.code = code;
  }
}

function mediaType(response) {
  return response.headers.get("content-type")?.split(";", 1)[0].trim().toLowerCase();
}

const forbiddenBody = '{"error":{"code":"CAPABILITY_FORBIDDEN"}}';

function cancelBody(body, reason) {
  void body?.cancel(reason).catch(() => {});
}

function throwIfCancelled(signal, body) {
  if (!signal?.aborted) return;
  cancelBody(body, signal.reason);
  signal.throwIfAborted();
}

function isAbortFailure(error, signal) {
  return Boolean(signal?.aborted || error?.name === "AbortError" || error instanceof TemporaryReadFailure);
}

/**
 * True only for the gateway's scoped refusal of one optional read: HTTP 403, exact `application/json`
 * and exact UTF-8 body `{"error":{"code":"CAPABILITY_FORBIDDEN"}}`. Any other 403, including
 * duplicate-key JSON, extra whitespace, an empty Authelia denial, or any 403 on Projects, Bootstrap,
 * Events or the session ends the browser session. A read aborted while its refusal body is in flight
 * rethrows its cancellation instead of ending the session.
 */
async function capabilityForbidden(response, path, signal) {
  if (corePaths.has(new URL(path, "https://checklist.invalid").pathname)) return false;
  if (response.headers.get("content-type") !== "application/json" || !response.body) return false;
  try {
    return (await readBody(response.body, errorBytes, {ignoreBOM: true, signal})).text === forbiddenBody;
  } catch (error) {
    signal?.throwIfAborted();
    if (isAbortFailure(error, signal)) throw error;
    return false;
  }
}

async function errorCode(response, signal) {
  if (mediaType(response) !== "application/json" || !response.body) {
    cancelBody(response.body);
    return null;
  }
  try {
    return JSON.parse((await readBody(response.body, errorBytes, {signal})).text)?.error?.code ?? null;
  } catch (error) {
    signal?.throwIfAborted();
    if (isAbortFailure(error, signal)) throw error;
    return null;
  }
}

const coded = new Set([400, 404, 409, 413, 422]);

async function refuseCoded(response, signal) {
  const code = await errorCode(response, signal);
  if (response.status === 409 && code === "CURSOR_RESET") throw new CursorReset();
  throw new ReadRefused(response.status, code);
}

async function refuse(response, path, signal) {
  const {status} = response;
  throwIfCancelled(signal, response.body);
  if (coded.has(status)) await refuseCoded(response, signal);
  if (status === 403 && await capabilityForbidden(response, path, signal)) throw new CapabilityRefused();
  cancelBody(response.body);
  signal?.throwIfAborted();
  if (status === 401 || status === 403) throw new AccessRequired();
  if (status === 429 || status >= 500) throw new TemporaryReadFailure();
  throw new ReadRefused(status, null);
}

async function readBody(body, limit = pageBytes, {ignoreBOM = false, signal = null} = {}) {
  throwIfCancelled(signal, body);
  const reader = body.getReader();
  const onAbort = () => cancelBody(reader, signal.reason);
  signal?.addEventListener("abort", onAbort, {once: true});
  const decoder = new TextDecoder("utf-8", {fatal: true, ignoreBOM});
  const chunks = [];
  let bytes = 0;
  try {
    while (true) {
      const {value, done} = await reader.read();
      signal?.throwIfAborted();
      if (done) break;
      bytes += value.byteLength;
      if (bytes > limit) throw new Error("Page exceeds byte limit");
      chunks.push(decoder.decode(value, {stream: true}));
    }
    chunks.push(decoder.decode());
    return {text: chunks.join(""), bytes};
  } catch (error) {
    if (signal?.aborted) {
      cancelBody(reader, signal.reason);
      signal.throwIfAborted();
    }
    try { await reader.cancel(); } catch { /* The stream may already be closed or aborted. */ }
    throw error;
  } finally {
    signal?.removeEventListener("abort", onAbort);
    reader.releaseLock();
  }
}

/** Read one GET response. Returns {status, text, bytes, etag}; status 304 carries no text. */
export async function readResponse(path, signal, {headers = {}, type = "application/json"} = {}) {
  const response = await host().fetch(path, {...applicationFetch, headers, signal});
  throwIfCancelled(signal, response.body);
  const etag = response.headers.get("etag");
  if (response.status === 304) {
    cancelBody(response.body);
    return {status: 304, text: null, bytes: 0, etag};
  }
  if (!response.ok || mediaType(response) !== type || !response.body) {
    if (response.ok) {
      cancelBody(response.body);
      throw new Error("Unexpected Checklist response type");
    }
    await refuse(response, path, signal);
  }
  const {text, bytes} = await readBody(response.body, pageBytes, {signal});
  return {status: response.status, text, bytes, etag};
}

export async function readPage(path, signal) {
  return (await readResponse(path, signal)).text;
}

/**
 * The text of one owner command's success envelope. Refusals throw the same errors as reads: a scoped
 * CAPABILITY_FORBIDDEN 403 keeps the session, any other 401/403 is AccessRequired, coded 4xx is ReadRefused
 * and 429/5xx is TemporaryReadFailure. Decode the returned text with `decodeCommandReceipt`.
 */
export async function writeText(response, path, signal = null) {
  throwIfCancelled(signal, response.body);
  if (response.ok && mediaType(response) === "application/json" && response.body) {
    return (await readBody(response.body, errorBytes * 4, {signal})).text;
  }
  if (response.ok) {
    cancelBody(response.body);
    throw new TemporaryReadFailure("Unexpected Checklist response type");
  }
  await refuse(response, path, signal);
  return null;
}

/** The web reads at most this many projects per reader, the authorization-read ceiling (CL-592). */
export const projectLimit = 2048;

async function followProjects(first, signal, decodeProjects) {
  if (!first.has_more) return first.projects;
  const projects = [...first.projects];
  for (let page = first; page.has_more;) {
    const path = `/v1/projects?cursor=${encodeURIComponent(page.next_cursor)}`;
    page = JSON.parse(decodeProjects(await readPage(path, signal)));
    projects.push(...page.projects);
    if (projects.length > projectLimit) throw new TemporaryReadFailure("Checklist project list exceeds its bound");
  }
  if (new Set(projects.map(project => project.id)).size !== projects.length) {
    throw new TemporaryReadFailure("Checklist project pages overlap");
  }
  return projects;
}

/**
 * The first decoded page from `readFirst` (Bootstrap or Projects) with the reader's whole project list: further
 * pages come from `/v1/projects?cursor=` (CL-592). A list that changes between pages answers CURSOR_RESET, and
 * the read restarts once from its first page.
 */
export async function readAllProjects(readFirst, signal, decodeProjects) {
  for (let attempt = 0; ; attempt += 1) {
    const first = await readFirst();
    try {
      return {first, projects: await followProjects(first, signal, decodeProjects)};
    } catch (error) {
      if (!(error instanceof CursorReset) || attempt > 0) throw error;
    }
  }
}

export function chooseProject(projects, current = null) {
  return projects.find(project => project.id === current)
    ?? projects.find(project => project.tickets_readable)
    ?? projects[0]
    ?? null;
}

export class BrowserSession {
  #csrf = null;
  #active = false;
  #onRefused;

  constructor(onRefused) {
    this.#onRefused = onRefused;
  }

  /** The browser site's CSRF token, or null in the Mac shell and before the session opens. */
  get csrfToken() { return this.#csrf; }

  /** True while an established session may read and write. */
  get active() { return this.#active; }

  clear() {
    this.#csrf = null;
    this.#active = false;
  }

  async protect(signal, read) {
    try {
      const value = await read();
      signal.throwIfAborted();
      return value;
    } catch (error) {
      if (error instanceof AccessRequired) {
        signal.throwIfAborted();
        this.clear();
        this.#onRefused();
      }
      throw error;
    }
  }

  async bootstrap(signal, decodeBootstrap, decodeProjects = decodeBootstrap) {
    this.clear();
    return this.protect(signal, async () => {
      const csrf = await host().openSession(() => readPage("/v1/web/session", signal), signal);
      const readFirst = async () => JSON.parse(decodeBootstrap(await readPage("/v1/workspace/bootstrap", signal)));
      const {first, projects} = await readAllProjects(readFirst, signal, decodeProjects);
      const snapshot = {...first, projects};
      signal.throwIfAborted();
      this.#csrf = csrf;
      this.#active = true;
      return snapshot;
    });
  }
}

export function desktopOverview(page) {
  return page.kind === "desktop" && page.capabilities?.chrome === "host" &&
    page.capabilities.start?.surface === "overview";
}

// The verified Overview host can start the decoder while the workspace modules load.
// Keep even a rejected initialization for the normal startup error path in this view.
const overviewCores = new WeakMap();
export function loadWebCore(timeout = deadlineMilliseconds) {
  const page = host();
  if (!desktopOverview(page)) return initializeCore(timeout);
  if (!overviewCores.has(page)) overviewCores.set(page, initializeCore(timeout));
  return overviewCores.get(page);
}

const coreFile = () => new URL("./checklist_web_core_bg.wasm", import.meta.url);
let coreTag = null;

/** Asks for the headers of a file of this page, as the web site has it now. */
export const askRelease = () => fetch(coreFile(), {...applicationFetch, method: "HEAD", signal: AbortSignal.timeout(deadlineMilliseconds)});

/**
 * Whether the web site has other files now than those of this page. The web edge gives the files of each release a tag of their own, also when their bytes are the same, and
 * keeps it when only its rules change. False when nobody can tell.
 */
export async function isReleaseGone() {
  if (!coreTag) return false;
  const {ok, headers} = await askRelease(), tag = ok && headers.get("ETag");
  return Boolean(tag) && tag !== coreTag;
}

async function initializeCore(milliseconds) {
  const request = new AbortController();
  let timer;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => {
      request.abort();
      reject(request.signal.reason);
    }, milliseconds);
  });
  try {
    return await Promise.race([(async () => {
      const binding = await import("./checklist_web_core.js");
      request.signal.throwIfAborted();
      const response = await fetch(coreFile(), {signal: request.signal, redirect: "error"});
      if (!response.ok) throw new Error("WebAssembly download failed");
      coreTag = response.headers.get("ETag");
      await binding.default({module_or_path: response});
      return binding;
    })(), timeout]);
  } finally {
    clearTimeout(timer);
    request.abort();
  }
}
