/** Browser-only replacement for ReleaseNotice. A reload always requires a clean page and a click. */
const fields = 'textarea,input,select,[contenteditable]:not([contenteditable="false"]),[role="textbox"]';
const build = /^[a-f0-9]{64}$/i;

function edited(field, touched) {
  if (field.readOnly || ["hidden", "button", "submit", "reset", "image"].includes(field.type)) return false;
  if (field.type === "file") return Boolean(field.files?.length);
  if (["checkbox", "radio"].includes(field.type)) return field.checked !== field.defaultChecked;
  if (field.options) return touched && [...field.options].some(option => option.selected !== option.defaultSelected);
  return textEdited(field, touched);
}

function textEdited(field, touched) {
  if (field.isContentEditable || field.value === undefined) return Boolean(field.textContent) || touched;
  if (field.type === "search" && !field.form) return false;
  return field.value !== (field.defaultValue ?? "") || (touched && Boolean(field.value));
}

function hasDraft(value, seen) {
  if (!value || typeof value !== "object") return Boolean(value);
  if (seen.has(value)) return false;
  seen.add(value);
  if (typeof Blob !== "undefined" && value instanceof Blob) return true;
  const values = value instanceof Map || value instanceof Set ? [...value.values()] : Object.values(value);
  return values.some(item => hasDraft(item, seen));
}

export function hasUnsent(forms, doc, touched = new WeakSet()) {
  for (const state of forms.values()) {
    if (state.busy || state.retry || hasDraft(state.draft, new Set())) return true;
  }
  return [...doc.querySelectorAll(fields)].some(field => edited(field, touched.has(field)));
}

function isInventory(inventory) {
  return inventory?.schema_version === 1 && Array.isArray(inventory.files) && inventory.files.length > 0
    && inventory.files.every(row => row && build.test(row.sha256) && typeof row.path === "string");
}

async function manifestVersion(response, preferDigest) {
  if (!response.ok || response.redirected) return null;
  const digest = response.headers.get("X-Checklist-Web-SHA256");
  if (build.test(digest)) return "build:" + digest;
  if (!/^application\/json\b/i.test(response.headers.get("Content-Type"))) return null;
  const data = await response.arrayBuffer();
  if (!data.byteLength || data.byteLength > 262144) return null;
  const inventory = JSON.parse(new TextDecoder().decode(data));
  if (!isInventory(inventory)) return null;
  const tag = response.headers.get("ETag");
  if (tag && !preferDigest) return "manifest:" + tag;
  const bytes = await crypto.subtle.digest("SHA-256", data);
  return "build:" + Array.from(new Uint8Array(bytes), n => n.toString(16).padStart(2, "0")).join("");
}

/** The current private edge serves exact assets only. Keep the same probe after establishing a baseline. */
export function releaseProbe(request, initialDigest = null) {
  let assetsOnly = false;
  let knownManifest = false;
  let preferDigest = Boolean(initialDigest);
  return async () => {
    const options = {credentials: "same-origin", cache: "no-store", redirect: "error", mode: "same-origin",
      signal: AbortSignal.timeout(10000)};
    if (!assetsOnly) {
      const response = await request("/asset-manifest.json", options);
      if (response.status !== 404) {
        const version = await manifestVersion(response, preferDigest);
        if (version) knownManifest = true;
        if (version?.startsWith("build:")) preferDigest = true;
        return version;
      }
      if (preferDigest || knownManifest) return null;
      assetsOnly = true;
    }
    const tags = await Promise.all(["workspace-boot.js", "main.js", "checklist_web_core_bg.wasm", "style.css"].map(async path => {
      const result = await request("/" + path, {...options, method: "HEAD"});
      return result.ok && !result.redirected && result.headers.get("ETag");
    }));
    return tags.every(Boolean) ? "assets:" + JSON.stringify(tags) : null;
  };
}

export class ReleaseNotice {
  #baseline = null;
  #inFlight = null;
  #notice = null;
  #touched = new WeakSet();
  #lifetime = new AbortController();
  #last = -Infinity;
  #composing = false;

  constructor(forms, place, reload = () => window.location.reload(), options = {}) {
    const win = options.window ?? window;
    this.forms = forms;
    this.place = place;
    this.reload = reload;
    this.doc = win.document;
    if (win.__checklistHost || !/^https?:$/.test(win.location.protocol)) return;
    const digest = this.doc.querySelector('meta[name="checklist-web-sha256"]')?.content;
    if (build.test(digest)) this.#baseline = "build:" + digest;
    this.probe = options.probe ?? releaseProbe(win.fetch.bind(win), this.#baseline);
    this.#subscribe(win, options.interval ?? 60000);
    void this.look(true);
  }

  #subscribe(win, interval) {
    const {signal} = this.#lifetime;
    const check = () => { if (!this.doc.hidden) void this.look(true); };
    const timer = win.setInterval(check, interval);
    signal.addEventListener("abort", () => win.clearInterval(timer));
    for (const name of ["pageshow", "online", "checklist:sse-reconnect"]) win.addEventListener(name, check, {signal});
    this.doc.addEventListener("visibilitychange", check, {signal});
    win.addEventListener("pagehide", event => { if (!event.persisted) this.stop(); }, {signal});
    for (const name of ["input", "change"]) {
      this.doc.addEventListener(name, event => this.#touched.add(event.target), {signal, capture: true});
    }
    this.doc.addEventListener("compositionstart", () => { this.#composing = true; }, {signal});
    this.doc.addEventListener("compositionend", () => { this.#composing = false; }, {signal});
    // A completed fetch of /v1/events is the start of the stream's reconnect cycle.
    if (win.PerformanceObserver?.supportedEntryTypes?.includes("resource")) {
      const observer = new win.PerformanceObserver(list => {
        if (list.getEntries().some(row => row.name === win.location.origin + "/v1/events")) check();
      });
      observer.observe({type: "resource"});
      signal.addEventListener("abort", () => observer.disconnect());
    }
  }

  get isShown() { return this.#notice !== null; }

  stop() {
    this.#lifetime.abort();
    this.#notice?.remove();
    this.#notice = null;
  }

  async look(immediate = false) {
    if (!this.probe || this.#lifetime.signal.aborted) return false;
    if (this.#inFlight) return this.#inFlight;
    if (!immediate && Date.now() - this.#last < 60000) return this.isShown;
    this.#last = Date.now();
    this.#inFlight = this.#check().finally(() => { this.#inFlight = null; });
    return this.#inFlight;
  }

  async #check() {
    let current;
    try { current = await this.probe(); } catch { return this.isShown; }
    if (!current || this.#lifetime.signal.aborted) return this.isShown;
    this.#baseline ??= current;
    // Never compare different kinds of validator, e.g. a temporarily missing manifest.
    if (current.split(":")[0] !== this.#baseline.split(":")[0]) return this.isShown;
    if (current === this.#baseline) {
      this.#notice?.remove();
      this.#notice = null;
    } else if (!this.isShown) this.#show();
    return this.isShown;
  }

  #show() {
    const box = this.doc.createElement("div");
    box.className = "notice release-notice";
    const text = this.doc.createElement("p");
    text.setAttribute("role", "status");
    text.textContent = "Checklist was updated. Reload when you’re ready.";
    const button = this.doc.createElement("button");
    button.type = "button";
    button.dataset.key = "release:reload";
    button.textContent = "Reload";
    button.addEventListener("click", () => {
      if (this.#notice !== box) return;
      if (this.#composing || hasUnsent(this.forms, this.doc, this.#touched)) {
        text.textContent = "Finish sending or clear your changes before reloading. Your draft is still here.";
        return;
      }
      this.reload();
    });
    box.append(text, button);
    this.place.append(box);
    this.#notice = box;
  }
}

/** Attach periodic and lifecycle version checks to the existing workspace ReleaseNotice without replacing its CL-1026 contract. */
export function watchRelease(notice, {window: win = window, interval = 60000} = {}) {
  if (!notice || win.__checklistHost || !/^https?:$/.test(win.location?.protocol ?? "")) return notice;
  const lifetime = new AbortController();
  const {signal} = lifetime;
  const check = () => { if (!win.document?.hidden) void notice.look(false); };
  const timer = win.setInterval(check, interval);
  signal.addEventListener("abort", () => win.clearInterval(timer));
  for (const name of ["pageshow", "online", "checklist:sse-reconnect"]) win.addEventListener(name, check, {signal});
  win.document?.addEventListener("visibilitychange", check, {signal});
  win.addEventListener("pagehide", event => { if (!event.persisted) lifetime.abort(); }, {signal});
  notice.stop = () => lifetime.abort();
  return notice;
}
