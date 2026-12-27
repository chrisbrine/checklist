/* Real Chromium browser layout, contrast (>= 4.5:1), 320px/180%/200% overflow & CSP/XSS check for CL-864 T4. */
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import http from "node:http";
import {extname, join} from "node:path";
import {after, before, test} from "node:test";
import {fileURLToPath} from "node:url";
import {Tab, findBrowser} from "./testing/browser.js";

const webRoot = fileURLToPath(new URL("./", import.meta.url));
const browserBin = findBrowser();
const skip = browserBin ? false : "Chromium not found in ~/.cache/ms-playwright";
const csp = "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";
const mimeMap = {".js": "text/javascript; charset=utf-8", ".css": "text/css; charset=utf-8", ".html": "text/html; charset=utf-8"};

const harnessHtml = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="color-scheme" content="light dark"><title>Checklist T4</title><link rel="stylesheet" href="/tokens.css"><link rel="stylesheet" href="/style.css"><link rel="stylesheet" href="/notes.css"><script type="module" src="/__t4_harness.js"></script></head><body><div id="shell" class="shell" data-view="detail"><main id="main" class="pane list-pane"><h1 id="main-heading">Tickets</h1></main><aside id="detail" class="pane detail-pane" aria-labelledby="detail-heading"><div class="pane-head"><h2 id="detail-heading" tabindex="-1">CL-917 Notes &amp; Files</h2></div><div id="detail-body"></div></aside></div></body></html>`;

const harnessJs = `
import {NotesPanelState, renderNotesPanel} from "/detail-notes.js";
import {renderFilesPanel} from "/detail-files.js";
import {OwnerWrites, browserDesktopNotice, composer} from "/write-view.js";

const now = "2026-12-26T18:00:00Z";
const sha = "a".repeat(64);
const historyRows = [
  {id: "evt-1", project_id: "proj-demo", task_id: "task-1", kind: "event", event: "task_transition", actor: "Painter", origin: "agent", occurred_at: now, text_preview: "Moved to Review", truncated: false, delivery_state: null},
  {id: "msg-1", project_id: "proj-demo", task_id: "task-1", kind: "message", event: "note", actor: "Painter\\u202E", origin: "agent", occurred_at: now, text_preview: "Proposing layout change <script>window.__pwn=1</script>", truncated: false, delivery_state: "queued", revision_state: "corrected", is_own: false, purpose: "decision", action_requested: "Confirm spacing", expected_response_state: "pending", related: [{id: "task-2", project_id: "proj-demo", key: "CL-102", title: "Foundation contract", status_name: "In progress", status_category: "active"}]},
  {id: "msg-own", project_id: "proj-demo", task_id: "task-1", kind: "message", event: "note", actor: "Owner", origin: "human_ui", occurred_at: now, text_preview: "Verified contrast at 320 px and 180% text.", truncated: false, delivery_state: "acknowledged", is_own: true},
];
const noteDetail = {
  id: "msg-1", project_id: "proj-demo", parent: "ticket", parent_id: "task-1", author: "Painter", origin: "agent", created_at: now,
  purpose: "decision", action_requested: "Confirm spacing", reply_state: "pending",
  text: "Proposing layout change <script>window.__pwn=1</script>", content_json: null, content_verified: true, is_own: false,
  revision_state: "corrected", revisions: [{id: "rev-1", kind: "correction", text: "Updated spacing values for 180% text.", content_json: null, author: "Painter", created_at: now}],
  more_revisions: false, related: historyRows[1].related, files: [{attachment_id: "att-1", name: "report.xml", version: "1", sha256: sha, availability: "available", role: "log"}], request_id: null,
};
const attachments = [
  {id: "att-1", project_id: "proj-demo", task_id: "task-1", version: "1", sha256: sha, media_type: "text/plain", display_name: "layout-check-with-long-filename-for-320px-wrapping.txt", preview_available: false, availability: "available", revision: "2", size: "12480", description: "Measured heights across viewports", kept: true, is_reference: false, added_at: now},
  {id: "att-2", project_id: "proj-demo", task_id: "task-1", version: "1", sha256: sha, media_type: "image/png", display_name: "cleaned-capture.png", preview_available: false, availability: "cleaned", revision: "3", size: "48120", description: "Old build capture", kept: false, cleaned_at: now, is_reference: false, added_at: now},
];
const earlierFiles = {rows: [
  {id: "att-old-1", project_id: "proj-demo", task_id: "task-1", revision: "4", name: "initial-capture.png", size: "48120", description: "Earlier draft", added_at: now, unlinked_at: now, can_restore: true, reason: null},
  {id: "att-old-2", project_id: "proj-demo", task_id: "task-1", revision: "2", name: "temp-trace.log", size: "12040", description: null, added_at: now, unlinked_at: now, can_restore: false, reason: "Removed during retention cleanup"},
], has_more: false, next_cursor: null};

const notesState = new NotesPanelState();
notesState.details.set("msg-1", noteDetail);
notesState.deliveryOpen.add("msg-1");
notesState.revisionsOpen.add("msg-1");
notesState.deliveries.set("msg-1", {status: "ready", error: null, next: null, rows: [
  {id: "del-1", message_id: "msg-1", recipient: "Painter", role: "coordinator", state: "acknowledged", created_at: now, queued_at: now, acknowledged_at: now, steps: [{text: "Acknowledged by coordinator", actor: "Painter", at: now}]},
  {id: "del-2", message_id: "msg-1", recipient: null, role: "reviewer", state: "queued", created_at: now, queued_at: now, steps: [{text: "Queued for pickup", actor: null, at: now}]},
]});

const writes = new OwnerWrites({state: {projects: [{id: "proj-demo", writable_actions: ["message_send"]}]}});
const fakeDesktop = {available: true, can: () => true, ask: async () => ({})};
let view = "notes-browser", submitted = [];

function paint() {
  const body = document.getElementById("detail-body");
  if (view === "notes-browser") {
    body.replaceChildren(renderNotesPanel({
      projectId: "proj-demo", parentId: "task-1", notesState,
      history: {rows: historyRows, next: null, status: "ready", error: null},
      onNotesMode: mode => { notesState.setMode(mode); paint(); },
      onToggleDelivery: (id, open) => { open ? notesState.deliveryOpen.add(id) : notesState.deliveryOpen.delete(id); paint(); },
      onToggleRevisions: (id, open) => { open ? notesState.revisionsOpen.add(id) : notesState.revisionsOpen.delete(id); paint(); },
      composer: () => composer({key: "note:browser", label: "Owner note", action: "Post note", writes, render: paint, desktopNote: browserDesktopNotice, send: async text => { submitted.push(text); return null; }}),
    }));
  } else if (view === "files-desktop") {
    body.replaceChildren(renderFilesPanel({
      projectId: "proj-demo", taskId: "task-1", host: fakeDesktop, earlierOpen: true,
      attachments: {rows: attachments, next: null, status: "ready", error: null}, earlierFiles,
      fileHandles: new Map([["att-1", "0123456789abcdef0123456789abcdef"]]),
      earlierHandles: new Map([["att-old-1", "fedcba9876543210fedcba9876543210"]]),
    }));
  } else {
    body.replaceChildren(renderNotesPanel({projectId: "proj-demo", parentId: "triage-1", parentKind: "triage", history: {rows: [historyRows[2]], next: null, status: "ready", error: null}}));
  }
}
window.__t4 = {
  show(name, scale = 1) { view = name; document.documentElement.style.setProperty("--text-scale", String(scale)); paint(); return true; },
  submitted: () => submitted,
};
paint();
`;

function startServer() {
  return new Promise(resolve => {
    const server = http.createServer((req, res) => {
      const path = new URL(req.url, "http://127.0.0.1").pathname;
      const headers = {"Content-Security-Policy": csp, "Cache-Control": "no-store", "X-Content-Type-Options": "nosniff"};
      if (path === "/__t4_harness.html") return res.writeHead(200, {...headers, "Content-Type": mimeMap[".html"]}).end(harnessHtml);
      if (path === "/__t4_harness.js") return res.writeHead(200, {...headers, "Content-Type": mimeMap[".js"]}).end(harnessJs);
      if (!/^\/[A-Za-z0-9._-]+\.(js|css)$/.test(path)) return res.writeHead(404, headers).end();
      try { res.writeHead(200, {...headers, "Content-Type": mimeMap[extname(path)]}).end(readFileSync(join(webRoot, path.slice(1)))); }
      catch { res.writeHead(404, headers).end(); }
    });
    server.listen(0, "127.0.0.1", () => resolve({server, origin: `http://127.0.0.1:${server.address().port}`}));
  });
}

function measureContrasts() {
  const canvas = document.createElement("canvas").getContext("2d", {willReadFrequently: true});
  const lin = c => (c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
  const rgba = color => { canvas.clearRect(0, 0, 1, 1); canvas.fillStyle = color; canvas.fillRect(0, 0, 1, 1); return [...canvas.getImageData(0, 0, 1, 1).data]; };
  const lum = color => rgba(color).slice(0, 3).map(v => lin(v / 255)).reduce((s, v, i) => s + v * [0.2126, 0.7152, 0.0722][i], 0);
  const bgOf = node => { for (let n = node; n; n = n.parentElement) { const c = getComputedStyle(n).backgroundColor; if (rgba(c)[3] > 250) return c; } return getComputedStyle(document.body).backgroundColor; };
  const weak = [];
  let min = Infinity;
  for (const node of document.querySelectorAll("#detail *")) {
    const words = [...node.childNodes].filter(c => c.nodeType === Node.TEXT_NODE).map(c => c.textContent.trim()).join(" ");
    if (!words || !node.checkVisibility() || node.closest(".visually-hidden, svg")) continue;
    const [hi, lo] = [lum(getComputedStyle(node).color), lum(bgOf(node))].sort((a, b) => b - a);
    const ratio = (hi + 0.05) / (lo + 0.05);
    min = Math.min(min, ratio);
    if (ratio < 4.5) weak.push(`${words.slice(0, 32)} (${ratio.toFixed(2)})`);
  }
  return {min, weak};
}

let server, origin, tab;
before(async () => {
  if (skip) return;
  ({server, origin} = await startServer());
  tab = await Tab.open(browserBin, {width: 1280, height: 900});
  await tab.send("Page.navigate", {url: `${origin}/__t4_harness.html`});
  await tab.until("t4 harness ready", () => Boolean(window.__t4));
});
after(async () => { await tab?.close(); server?.close(); });

test("T4 Notes and Files pass >= 4.5:1 light/dark contrast, zero overflow at 320px/180%/200%, and zero raw hashes/XSS", {skip}, async t => {
  const rooms = [[1280, 900, 1], [320, 640, 1], [320, 640, 1.8], [640, 450, 1]];
  const mins = {light: Infinity, dark: Infinity};
  for (const viewName of ["notes-browser", "files-desktop", "triage-browser"]) {
    for (const scheme of ["light", "dark"]) {
      await tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: scheme}]});
      for (const [width, height, scale] of rooms) {
        await tab.send("Emulation.setDeviceMetricsOverride", {width, height, deviceScaleFactor: 1, mobile: width <= 375});
        await tab.run((v, sc) => window.__t4.show(v, sc), viewName, scale);
        const overflow = await tab.run(() => Math.max(document.scrollingElement.scrollWidth, innerWidth) - innerWidth);
        assert.ok(overflow <= 0, `${viewName} ${scheme} ${width}x${height}@${scale}: overflow ${overflow}px`);
        if (width === 1280 && scale === 1) {
          const contrast = await tab.run(measureContrasts);
          assert.deepEqual(contrast.weak, [], `${viewName} ${scheme}: weak contrast`);
          mins[scheme] = Math.min(mins[scheme], contrast.min);
          const check = await tab.run(() => ({
            pwn: window.__pwn ?? null,
            hasHash: /[0-9a-f]{64}/.test(document.getElementById("detail-body").innerText),
            hasBidi: /[\u202A-\u202E\u2066-\u2069]/.test(document.getElementById("detail").innerText),
          }));
          assert.deepEqual(check, {pwn: null, hasHash: false, hasBidi: false}, `${viewName} security/hash check`);
        }
      }
    }
  }
  assert.deepEqual(tab.problems, [], "zero CSP or runtime exceptions");
  t.diagnostic(`Chromium T4 views x 4 rooms x light/dark OK; min contrast ${mins.light.toFixed(2)} light, ${mins.dark.toFixed(2)} dark`);
});

test("interactive Notes/Events/All filter and Cmd+Return plain note submit work in Chromium", {skip}, async () => {
  await tab.send("Emulation.setDeviceMetricsOverride", {width: 1280, height: 900, deviceScaleFactor: 1, mobile: false});
  await tab.run(() => window.__t4.show("notes-browser", 1));
  const counts = await tab.run(() => {
    document.querySelector("[data-key='notes-mode:events']").click();
    const eventsOnly = document.querySelectorAll(".event-card").length;
    const notesHidden = document.querySelectorAll(".note-card").length;
    document.querySelector("[data-key='notes-mode:notes']").click();
    const notesOnly = document.querySelectorAll(".note-card").length;
    const eventsHidden = document.querySelectorAll(".event-card").length;
    const ta = document.querySelector("textarea");
    ta.value = "Quick browser note";
    ta.dispatchEvent(new Event("input", {bubbles: true}));
    ta.dispatchEvent(new KeyboardEvent("keydown", {key: "Enter", metaKey: true, bubbles: true}));
    return {eventsOnly, notesHidden, notesOnly, eventsHidden, submitted: window.__t4.submitted()};
  });
  assert.deepEqual(counts, {eventsOnly: 1, notesHidden: 0, notesOnly: 2, eventsHidden: 0, submitted: ["Quick browser note"]});
  assert.deepEqual(tab.problems, []);
});
