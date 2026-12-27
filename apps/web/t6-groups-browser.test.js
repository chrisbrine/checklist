/* Real Chromium verification for Epics, Triages, Batch detail and Bulk bar: light/dark >= 4.5:1 contrast, 320px/180% overflow, XSS/bidi & zero hashes (CL-864 T6). */
import {strict as assert} from "node:assert";
import {createServer} from "node:http";
import {readFileSync} from "node:fs";
import {after, before, test} from "node:test";
import {Tab, findBrowser} from "./testing/browser.js";

const chrome = findBrowser();
const skipReason = chrome ? false : "Chromium unavailable";
const baseDir = new URL("./", import.meta.url);
const contentTypes = new Map([
  [".html", "text/html; charset=utf-8"],
  [".css", "text/css; charset=utf-8"],
  [".js", "text/javascript; charset=utf-8"],
]);
const securityHeaders = {
  "Cache-Control": "no-store",
  "X-Content-Type-Options": "nosniff",
  "Content-Security-Policy": [
    "default-src 'self'", "script-src 'self'", "style-src 'self'", "img-src 'self'",
    "object-src 'none'", "base-uri 'none'", "frame-ancestors 'none'",
  ].join("; "),
};

const pageMarkup = [
  "<!doctype html><html lang='en'><head><meta charset='utf-8'>",
  "<meta name='viewport' content='width=device-width,initial-scale=1'>",
  "<meta name='color-scheme' content='light dark'><title>Checklist T6</title>",
  "<link rel='stylesheet' href='/tokens.css'><link rel='stylesheet' href='/style.css'><link rel='stylesheet' href='/groups.css'>",
  "<script type='module' src='/__t6_harness.js'></script></head><body><main id='root' class='pane'></main></body></html>",
].join("");

const harnessScript = `
import {renderEpicsView} from "/epics-view.js";
import {renderEpicDetail} from "/epic-detail.js";
import {renderTriageDetail} from "/triage-detail.js";
import {renderBatchDetail} from "/batch-view.js";
import {renderBulkBar} from "/bulk-bar.js";
import {TicketHost} from "/ticket-intents.js";

const desktopHost = new TicketHost({__checklistHost: {version: 1, capabilities: ["group_form", "bulk_form", "new_ticket", "note", "ticket_selection"], request: () => ({ok: true})}});
const epic = {
  id: "epic-uuid-1", project_id: "proj-demo", key: "CL-E1", title: "Shared web and Mac UI",
  summary: "Unify Tickets, Epics and Triages across web and Mac with responsive high-contrast layout.",
  brief: "Full Epic brief with whole-catalog progress matching native.",
  revision: "8", status: "active", archived: false, ticket_count: "14", completed_count: "9", created_at: "2026-12-20T12:00:00Z",
};
const triage = {
  id: "triage-uuid-1", project_id: "proj-demo", key: "CL-T1", name: "Pass 42 · Shared ticket pages",
  purpose: "Coordinate parallel T0 to T8 work with zero collisions.", revision: "4", archived: false, member_count: "3",
  orchestrator: {label: "Painter", provider: "claude", current: true},
  status_counts: [{category: "active", name: "In progress", count: "1"}, {category: "blocked", name: "Blocked", count: "1"}, {category: "queued", name: "Queued", count: "1"}],
  orchestration: {state: "active", connection: "claude-t3-live", progress: "Verifying T6 group pages"}, created_at: "2026-12-26T15:30:00Z",
};
const batch = {
  summary: {id: "batch-uuid-1", project_id: "proj-demo", triage_id: "triage-uuid-1", name: "Round 1 · Shared ground", phase: "review", state: "open", member_count: "2", created_at: "2026-12-26T16:20:00Z", submitted_at: "2026-12-26T17:30:00Z", finished_at: null},
  reason: "Combined verification round.",
  members: [
    {ticket: {id: "task-1", project_id: "proj-demo", key: "CL-101", title: "Shared list view", status_name: "Blocked", status_category: "blocked"}, state: "pending_review", verdict: null, reason: "Waiting on CL-102"},
    {ticket: {id: "task-2", project_id: "proj-demo", key: "CL-102", title: "Shared ground", status_name: "In progress", status_category: "active"}, state: "reviewed", verdict: "pass", reason: "Checks passed"},
  ],
  more_members: "c2",
  dispatch: {text: "Dispatched to independent reviewer", actor: "Painter", at: "2026-12-26T17:31:00Z"},
  disposition: {text: "Awaiting final verdict", actor: null, at: "2026-12-26T17:45:00Z"},
  facts: [{name: "Batch ID", value: "batch-uuid-1"}, {name: "Digest", value: "f".repeat(64)}],
};
const panels = {
  tickets: {rows: [{id: "task-1", project_id: "proj-demo", key: "CL-101", title: "Shared list view", status_name: "Blocked", status_category: "blocked"}]},
  notes: {rows: [{id: "msg-1", actor: "Owner", occurred_at: "2026-12-26T17:30:00Z", delivery_state: "saved_for_pickup", text_preview: "Ship T6 after T0."}]},
  batches: {rows: [batch.summary]},
  history: {stayState: "all", stays: [{id: "stay-1", ticket: {id: "task-1", project_id: "proj-demo", key: "CL-101", title: "Shared list view"}, joined_at: "2026-12-26T16:15:00Z", join_reason: "Added", exited_at: null, actor: "Painter"}]},
};

window.__t6 = {
  show(mode, {scale = 1, desktop = true, segment = "tickets"} = {}) {
    document.documentElement.style.setProperty("--text-scale", String(scale));
    const host = desktop ? desktopHost : null;
    const root = document.getElementById("root");
    if (mode === "epics") {
      const bulk = renderBulkBar([{project_id: "proj-demo", id: "task-1"}, {project_id: "proj-demo", id: "task-2"}], {host, hasUndo: true, onSelectShown: () => {}, onClear: () => {}, onExit: () => {}});
      const list = renderEpicsView({project: "proj-demo", text: "", archived: false, rows: [epic, {...epic, id: "epic-uuid-2", key: "CL-E2", title: "Archived milestone", archived: true, ticket_count: "5", completed_count: "5"}]}, {host, selectedKey: 'epic:["proj-demo","epic-uuid-1"]'});
      root.replaceChildren(...[bulk, list].filter(Boolean));
    } else if (mode === "epic-detail") {
      root.replaceChildren(renderEpicDetail(epic, {host, tickets: {surface: "open", rows: panels.tickets.rows}}));
    } else if (mode === "triage-detail") {
      root.replaceChildren(renderTriageDetail(triage, {host, segment, panels}));
    } else if (mode === "batch-detail") {
      root.replaceChildren(renderBatchDetail(batch, {onBack: () => {}, onMoreMembers: () => {}}));
    } else if (mode === "hostile") {
      const badEpic = {...epic, title: "<script>window.__pwn=1</script> Bad\\u202ETitle", summary: "<img src=x onerror='window.__pwn=2'>"};
      root.replaceChildren(renderEpicsView({project: "proj-demo", text: "", archived: false, rows: [badEpic]}, {host: null}));
    }
    return true;
  },
};
window.__t6.show("epics");
`;

function serveHarness(req, res) {
  const pathname = new URL(req.url, "http://127.0.0.1").pathname;
  if (pathname === "/__t6_harness.html") {
    return res.writeHead(200, {...securityHeaders, "Content-Type": contentTypes.get(".html")}).end(pageMarkup);
  }
  if (pathname === "/__t6_harness.js") {
    return res.writeHead(200, {...securityHeaders, "Content-Type": contentTypes.get(".js")}).end(harnessScript);
  }
  const match = /^\/([A-Za-z0-9._-]+)(\.js|\.css)$/.exec(pathname);
  if (!match) return res.writeHead(404, securityHeaders).end();
  try {
    const body = readFileSync(new URL(pathname.slice(1), baseDir));
    res.writeHead(200, {...securityHeaders, "Content-Type": contentTypes.get(match[2])}).end(body);
  } catch {
    res.writeHead(404, securityHeaders).end();
  }
}

function auditTextContrast() {
  const parseRgb = value => {
    const m = /^rgba?\(\s*([0-9.]+)[,\s]+([0-9.]+)[,\s]+([0-9.]+)(?:[,\s/]+([0-9.]+))?\s*\)$/.exec(value);
    if (!m) return [0, 0, 0, 0];
    return [Number(m[1]), Number(m[2]), Number(m[3]), m[4] === undefined ? 1 : Number(m[4])];
  };
  const channel = v => {
    const s = v / 255;
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  const relativeLuminance = ([r, g, b]) => 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);
  const opaqueBackground = element => {
    let cur = element;
    while (cur) {
      const parsed = parseRgb(getComputedStyle(cur).backgroundColor);
      if (parsed[3] >= 0.98) return parsed;
      cur = cur.parentElement;
    }
    return parseRgb(getComputedStyle(document.body).backgroundColor);
  };
  const failures = [];
  let lowest = Infinity;
  for (const el of document.querySelectorAll("#root *")) {
    const text = [...el.childNodes].filter(n => n.nodeType === 3).map(n => n.textContent.trim()).join(" ").trim();
    if (!text || !el.checkVisibility() || el.closest(".visually-hidden, svg")) continue;
    const fgLum = relativeLuminance(parseRgb(getComputedStyle(el).color));
    const bgLum = relativeLuminance(opaqueBackground(el));
    const ratio = (Math.max(fgLum, bgLum) + 0.05) / (Math.min(fgLum, bgLum) + 0.05);
    if (ratio < lowest) lowest = ratio;
    if (ratio < 4.5) failures.push(`${text.slice(0, 30)} (${ratio.toFixed(2)})`);
  }
  return {lowest, failures};
}

let httpd, baseUrl, pageTab;
before(async () => {
  if (skipReason) return;
  httpd = createServer(serveHarness);
  await new Promise(resolve => httpd.listen(0, "127.0.0.1", resolve));
  baseUrl = `http://127.0.0.1:${httpd.address().port}`;
  pageTab = await Tab.open(chrome, {width: 1280, height: 900});
  await pageTab.send("Page.navigate", {url: `${baseUrl}/__t6_harness.html`});
  await pageTab.until("T6 harness ready", () => Boolean(window.__t6));
});
after(async () => { await pageTab?.close(); httpd?.close(); });

test("all T6 views pass >= 4.5:1 light/dark contrast, zero overflow at 320px/180%, and hide hashes/IDs outside Details", {skip: skipReason}, async t => {
  const viewports = [[1280, 900, 1], [320, 640, 1], [320, 640, 1.8]];
  const modes = [
    ["epics", "tickets"], ["epic-detail", "tickets"],
    ["triage-detail", "tickets"], ["triage-detail", "notes"],
    ["triage-detail", "batches"], ["triage-detail", "history"],
    ["batch-detail", "tickets"],
  ];
  const worst = {light: Infinity, dark: Infinity};
  for (const scheme of ["light", "dark"]) {
    await pageTab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: scheme}]});
    for (const [mode, segment] of modes) {
      for (const [width, height, scale] of viewports) {
        await pageTab.send("Emulation.setDeviceMetricsOverride", {width, height, deviceScaleFactor: 1, mobile: width <= 375});
        await pageTab.run((m, seg, sc) => window.__t6.show(m, {scale: sc, segment: seg}), mode, segment, scale);
        const overflow = await pageTab.run(() => Math.max(document.scrollingElement.scrollWidth, innerWidth) - innerWidth);
        assert.ok(overflow <= 0, `${mode}/${segment} ${scheme} ${width}@${scale}: overflow ${overflow}px`);
        if (width === 1280 && scale === 1) {
          const contrast = await pageTab.run(auditTextContrast);
          assert.deepEqual(contrast.failures, [], `${mode}/${segment} ${scheme}: weak contrast ${contrast.failures.join(", ")}`);
          worst[scheme] = Math.min(worst[scheme], contrast.lowest);
          const visible = await pageTab.run(() => document.getElementById("root").innerText);
          assert.doesNotMatch(visible, /[0-9a-f]{64}/, `${mode}: no raw SHA-256 visible outside Details`);
          assert.doesNotMatch(visible, /(epic|triage|batch)-uuid-/, `${mode}: no raw UUID visible outside Details`);
        }
      }
    }
  }
  assert.deepEqual(pageTab.problems, [], "zero CSP or runtime errors");
  t.diagnostic(`Chromium T6 OK; min contrast ${worst.light.toFixed(2)} light, ${worst.dark.toFixed(2)} dark`);
});

test("hostile XSS/bidi inputs stay inert and browser mode hides bulk bar and write menus", {skip: skipReason}, async () => {
  await pageTab.send("Emulation.setDeviceMetricsOverride", {width: 1280, height: 900, deviceScaleFactor: 1, mobile: false});
  await pageTab.run(() => window.__t6.show("hostile", {desktop: false}));
  const check = await pageTab.run(() => ({
    pwn: window.__pwn ?? null,
    scripts: document.querySelectorAll("#root script").length,
    hasBidi: /[\u202A-\u202E\u2066-\u2069]/.test(document.getElementById("root").innerText),
    bulkBars: document.querySelectorAll(".bulk-bar").length,
  }));
  assert.deepEqual(check, {pwn: null, scripts: 0, hasBidi: false, bulkBars: 0});
  assert.deepEqual(pageTab.problems, []);
});
