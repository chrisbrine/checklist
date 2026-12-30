import {Backoff, readEvents} from "./events.js";
import {host} from "./host.js";
import {pause} from "./live-refresh.js";
import {AccessRequired} from "./read.js";
import {adminBridge} from "./workspace-admin-bridge.js";

// No URL, project link or browser capability selects this registry.
const pages = Object.freeze({
  settings: ["Project Settings", "workspace-admin-settings-style.css", () => import("./workspace-admin-settings-page.js")],
  storage: ["Storage and backups", "workspace-admin-storage-page.css", () => import("./workspace-admin-storage-page.js")],
  intake: ["Media setup and intake", "workspace-admin-intake-style.css", () => import("./workspace-admin-intake-page.js")],
  rounds: ["Media round management", "workspace-admin-rounds-page.css", () => import("./workspace-admin-rounds-page.js")],
});

export function loadAdminPanel(area) {
  return Object.hasOwn(pages, area) ? pages[area][2]() : null;
}

function stylesheet(href) {
  return new Promise((resolve, reject) => {
    const link = document.createElement("link");
    Object.assign(link, {rel: "stylesheet", href, onload: resolve, onerror: reject});
    document.head.append(link);
  });
}

function supported(opening, desktop) {
  const required = ["admin_read", "admin_draft", "admin_propose"];
  return opening.version === "1" && desktop?.version === 1 && typeof desktop.request === "function" &&
    Array.isArray(opening.requests) && Array.isArray(desktop.capabilities) &&
    desktop.capabilities.includes("admin_v1") &&
    required.every(name => opening.requests.includes(name) && desktop.capabilities.includes(name));
}

function session(area, transport, desktop) {
  const lifetime = new AbortController();
  const {signal} = lifetime;
  const history = {};
  let page, bridge, draining, edits, serial = 0;
  function detach(refresh = false) {
    if (bridge) draining = bridge.close();
    bridge = null;
    const previous = page;
    page = null;
    // Revoke the port before collecting input. Never hand a live control or
    // queued press to the next mount. A second frame can arrive while draining.
    try {
      if (!refresh) edits = undefined;
      else if (previous) edits = previous.suspend?.();
    } finally {
      document.body.replaceChildren();
      try { previous?.destroy(); } catch { /* Detached controls have no live port. */ }
    }
    return draining;
  }
  function close() {
    if (signal.aborted) return;
    lifetime.abort();
    detach();
    delete window.__checklistPage;
  }
  function fail() {
    if (signal.aborted) return;
    close();
    document.body.textContent = "Page unavailable. Choose Retry in Checklist or reopen this page.";
    void Promise.resolve().then(() => transport.request("failed")).catch(() => {});
  }
  window.addEventListener("pagehide", close, {once: true, signal});

  function start({mountAdmin}, title) {
    async function refresh() {
      const visit = ++serial;
      try {
        await detach(true)?.catch(() => {});
        if (signal.aborted || visit !== serial) return;
        draining = null;
        if (window.__checklistHost !== desktop) return fail();
        const root = document.createElement("main");
        root.setAttribute("aria-label", title);
        root.dataset.admin = area;
        root.tabIndex = -1;
        document.body.replaceChildren(back, reload, root);
        bridge = adminBridge(area, desktop, fail, history);
        page = mountAdmin(root, bridge.port, edits);
        edits = undefined;
        if (typeof page?.destroy !== "function") fail();
      } catch { fail(); }
    }
    document.title = title;
    const back = Object.assign(document.createElement("button"), {id: "back", hidden: true});
    back.addEventListener("click", () => {
      const root = document.querySelector("main");
      const previous = root?.querySelector('button[data-key="back"], button[data-key="home"]');
      if (previous) previous.click();
      else root?.focus();
    });
    const reload = Object.assign(document.createElement("button"), {id: "refresh", hidden: true});
    reload.addEventListener("click", refresh);
    window.__checklistPage = Object.freeze({version: 1, refresh});
    async function follow() {
      const backoff = new Backoff();
      let cursor = "view_0";
      while (!signal.aborted) {
        const started = performance.now();
        try {
          await readEvents(cursor, signal, frame => {
            if (frame.type === "reset") { cursor = "view_0"; void refresh(); }
            else { if (frame.cursor) cursor = frame.cursor; if (frame.type === "change") void refresh(); }
            return !signal.aborted;
          });
        } catch (error) {
          if (signal.aborted) return;
          if (error instanceof AccessRequired) return fail();
        }
        if (signal.aborted) return;
        if (performance.now() - started >= 15000) backoff.reset();
        await pause(backoff.next(), signal);
      }
    }
    void follow();
    return refresh();
  }
  return {start, fail, signal};
}

/** Called before normal workspace startup. Report an unsupported desktop page to the host for recovery. */
export async function startAdmin() {
  const transport = host(), opening = transport.capabilities;
  if (transport.kind !== "desktop" || opening?.start?.surface !== "administration") return false;
  const area = opening.start.area, desktop = window.__checklistHost;
  const screen = session(area, transport, desktop);
  if (typeof area !== "string" || !Object.hasOwn(pages, area) || !supported(opening, desktop)) {
    screen.fail();
    return true;
  }
  const [title, css, load] = pages[area];
  try {
    const [module] = await Promise.all([load(), stylesheet(css)]);
    if (!screen.signal.aborted) await screen.start(module, title);
  } catch { screen.fail(); }
  return true;
}
