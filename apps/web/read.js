import {applicationFetch, host} from "./host.js";

export {applicationFetch};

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

/**
 * True only for the gateway's scoped refusal of one optional read: HTTP 403, exact `application/json`
 * and exact UTF-8 body `{"error":{"code":"CAPABILITY_FORBIDDEN"}}`. Any other 403, including
 * duplicate-key JSON, extra whitespace, an empty Authelia denial, or any 403 on Projects, Bootstrap,
 * Events or the session ends the browser session.
 */
async function capabilityForbidden(response, path) {
  if (corePaths.has(new URL(path, "https://checklist.invalid").pathname)) return false;
  if (response.headers.get("content-type") !== "application/json" || !response.body) return false;
  try {
    return (await readBody(response.body, errorBytes, {ignoreBOM: true})).text === forbiddenBody;
  } catch {
    return false;
  }
}

async function errorCode(response) {
  if (mediaType(response) !== "application/json" || !response.body) return null;
  try {
    return JSON.parse((await readBody(response.body, errorBytes)).text)?.error?.code ?? null;
  } catch {
    return null;
  }
}

const coded = new Set([400, 404, 409, 413, 422]);

async function refuseCoded(response) {
  const code = await errorCode(response);
  if (response.status === 409 && code === "CURSOR_RESET") throw new CursorReset();
  throw new ReadRefused(response.status, code);
}

async function refuse(response, path) {
  const {status} = response;
  if (coded.has(status)) await refuseCoded(response);
  if (status === 403 && await capabilityForbidden(response, path)) throw new CapabilityRefused();
  void response.body?.cancel().catch(() => {});
  if (status === 401 || status === 403) throw new AccessRequired();
  if (status === 429 || status >= 500) throw new TemporaryReadFailure();
  throw new ReadRefused(status, null);
}

async function readBody(body, limit = pageBytes, {ignoreBOM = false} = {}) {
  const reader = body.getReader();
  const decoder = new TextDecoder("utf-8", {fatal: true, ignoreBOM});
  const chunks = [];
  let bytes = 0;
  try {
    while (true) {
      const {value, done} = await reader.read();
      if (done) break;
      bytes += value.byteLength;
      if (bytes > limit) throw new Error("Page exceeds byte limit");
      chunks.push(decoder.decode(value, {stream: true}));
    }
    chunks.push(decoder.decode());
    return {text: chunks.join(""), bytes};
  } catch (error) {
    try { await reader.cancel(); } catch { /* The stream may already be closed or aborted. */ }
    throw error;
  } finally {
    reader.releaseLock();
  }
}

/** Read one GET response. Returns {status, text, bytes, etag}; status 304 carries no text. */
export async function readResponse(path, signal, {headers = {}, type = "application/json"} = {}) {
  const response = await host().fetch(path, {...applicationFetch, headers, signal});
  const etag = response.headers.get("etag");
  if (response.status === 304) {
    void response.body?.cancel().catch(() => {});
    return {status: 304, text: null, bytes: 0, etag};
  }
  if (!response.ok || mediaType(response) !== type || !response.body) {
    if (response.ok) {
      void response.body?.cancel().catch(() => {});
      throw new Error("Unexpected Checklist response type");
    }
    await refuse(response, path);
  }
  const {text, bytes} = await readBody(response.body);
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
export async function writeText(response, path) {
  if (response.ok && mediaType(response) === "application/json" && response.body) {
    return (await readBody(response.body, errorBytes * 4)).text;
  }
  if (response.ok) {
    void response.body?.cancel().catch(() => {});
    throw new TemporaryReadFailure("Unexpected Checklist response type");
  }
  await refuse(response, path);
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

export async function loadWebCore(deadlineMilliseconds) {
  const request = new AbortController();
  let timer;
  const timeout = new Promise((_, reject) => {
    timer = setTimeout(() => {
      request.abort();
      reject(request.signal.reason);
    }, deadlineMilliseconds);
  });
  try {
    return await Promise.race([(async () => {
      const binding = await import("./checklist_web_core.js");
      request.signal.throwIfAborted();
      const url = new URL("./checklist_web_core_bg.wasm", import.meta.url);
      const response = await fetch(url, {signal: request.signal, redirect: "error"});
      if (!response.ok) throw new Error("WebAssembly download failed");
      await binding.default({module_or_path: response});
      return binding;
    })(), timeout]);
  } finally {
    clearTimeout(timer);
    request.abort();
  }
}
