export const applicationFetch = {
  mode: "cors", credentials: "same-origin", cache: "no-store", redirect: "error",
};

const pageBytes = 4 * 1024 * 1024;

export class AccessRequired extends Error {}
export class CursorReset extends Error {}
export class TemporaryReadFailure extends Error {}

function pageBody(response) {
  const type = response.headers.get("content-type")?.split(";", 1)[0].trim().toLowerCase();
  if (response.ok && type === "application/json" && response.body) return response.body;
  void response.body?.cancel().catch(() => {});
  if (response.status === 401 || response.status === 403) throw new AccessRequired();
  if (response.status === 409) throw new CursorReset();
  if (response.status === 429 || response.status >= 500) throw new TemporaryReadFailure();
  throw new Error("Read failed");
}

export async function readPage(path, signal) {
  const response = await fetch(path, {...applicationFetch, signal});
  const reader = pageBody(response).getReader();
  const decoder = new TextDecoder("utf-8", {fatal: true});
  const chunks = [];
  let bytes = 0;
  try {
    while (true) {
      const {value, done} = await reader.read();
      if (done) break;
      bytes += value.byteLength;
      if (bytes > pageBytes) throw new Error("Page exceeds byte limit");
      chunks.push(decoder.decode(value, {stream: true}));
    }
    chunks.push(decoder.decode());
    return chunks.join("");
  } catch (error) {
    try { await reader.cancel(); } catch { /* The stream may already be closed or aborted. */ }
    throw error;
  } finally {
    reader.releaseLock();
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
  #onRefused;

  constructor(onRefused) {
    this.#onRefused = onRefused;
  }

  get csrfToken() { return this.#csrf; }

  clear() { this.#csrf = null; }

  async protect(signal, read) {
    try {
      const value = await read();
      signal.throwIfAborted();
      return value;
    } catch (error) {
      if (error instanceof AccessRequired && !signal.aborted) {
        this.clear();
        this.#onRefused();
      }
      throw error;
    }
  }

  async bootstrap(signal, decodeBootstrap) {
    this.clear();
    return this.protect(signal, async () => {
      const session = JSON.parse(await readPage("/v1/web/session", signal));
      const csrf = session?.data?.csrf_token;
      if (typeof csrf !== "string" || !/^[A-Za-z0-9_-]{42}[AEIMQUYcgkosw048]$/.test(csrf)) {
        throw new Error("Invalid Checklist session");
      }
      const snapshot = JSON.parse(decodeBootstrap(await readPage("/v1/workspace/bootstrap", signal)));
      signal.throwIfAborted();
      this.#csrf = csrf;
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
