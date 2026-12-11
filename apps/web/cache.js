import {readResponse} from "./read.js";
import {cacheable, describe, normalize} from "./routes.js";

export const maxEntries = 8;
export const maxBytes = 16 * 1024 * 1024;
const strongTag = /^"[\x21\x23-\x7e]*"$/;

/** In-page memory of the last permitted representations, keyed by URL, session and decoder. */
export class ProjectionCache {
  #entries = new Map();
  #bytes = 0;

  constructor(decoderVersion) {
    this.decoderVersion = decoderVersion;
    this.sessionGeneration = 0;
  }

  get size() { return this.#entries.size; }
  get bytes() { return this.#bytes; }

  key(path) {
    return `${normalize(path)}\n${this.sessionGeneration}\n${this.decoderVersion}`;
  }

  get(path) {
    const key = this.key(path);
    const entry = this.#entries.get(key);
    if (!entry) return null;
    this.#entries.delete(key);
    this.#entries.set(key, entry);
    return entry;
  }

  /**
   * Remember one permitted representation. `generation` is the session generation captured when the
   * read started; a write from an older session (after an auth wipe or session reset) is dropped.
   */
  put(path, etag, text, bytes, generation = this.sessionGeneration) {
    if (generation !== this.sessionGeneration) return;
    const key = this.key(path);
    this.#remove(key);
    if (!cacheable(path) || !strongTag.test(etag ?? "") || bytes > maxBytes) return;
    this.#entries.set(key, {path, etag, text, bytes, info: describe(path)});
    this.#bytes += bytes;
    for (const [key] of this.#entries) {
      if (this.#entries.size <= maxEntries && this.#bytes <= maxBytes) break;
      this.#remove(key);
    }
  }

  #remove(key) {
    const entry = this.#entries.get(key);
    if (!entry) return;
    this.#bytes -= entry.bytes;
    this.#entries.delete(key);
  }

  /** Forget entries whose route matches `predicate(info, path)`, except the kept normalized paths. */
  invalidate(predicate, keep = new Set()) {
    for (const [key, entry] of [...this.#entries]) {
      if (!keep.has(normalize(entry.path)) && predicate(entry.info, entry.path)) this.#remove(key);
    }
  }

  /** Drop everything and start a new session generation. */
  clear() {
    this.#entries.clear();
    this.#bytes = 0;
    this.sessionGeneration += 1;
  }
}

/**
 * Read `path`, revalidating a cached representation with its exact strong tag.
 * Returns {text, revalidated}. A 304 without a matching entry retries once without a validator.
 */
export async function cachedRead(cache, path, signal, options = {}) {
  const generation = cache.sessionGeneration;
  const entry = cacheable(path) ? cache.get(path) : null;
  const headers = entry ? {"If-None-Match": entry.etag} : {};
  let reply = await readResponse(path, signal, {...options, headers});
  current(cache, generation);
  if (reply.status === 304) {
    if (entry && reply.etag === entry.etag) return {text: entry.text, revalidated: true};
    reply = await readResponse(path, signal, options);
    current(cache, generation);
    if (reply.status === 304) throw new Error("Checklist returned an unrequested 304");
  }
  cache.put(path, reply.etag, reply.text, reply.bytes, generation);
  return {text: reply.text, revalidated: false};
}

/** A read that started before an auth wipe or session reset never returns or stores its result. */
function current(cache, generation) {
  if (cache.sessionGeneration !== generation) throw new DOMException("The browser session changed", "AbortError");
}
