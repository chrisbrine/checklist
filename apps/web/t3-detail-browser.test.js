/* Real Chromium browser layout, contrast, responsive (320px/180%/200%), 20-series chart, XSS/CSP & DOMParser verification (CL-864 T3). */
import {after, before, test} from "node:test";
import assert from "node:assert/strict";
import {createServer} from "node:http";
import * as fs from "node:fs";
import * as path from "node:path";
import {fileURLToPath} from "node:url";
import {findBrowser, Tab} from "./testing/browser.js";

const t3Config = {
  root: fileURLToPath(new URL("./", import.meta.url)),
  bin: findBrowser(),
  headers: {
    "Content-Security-Policy": "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'",
    "Cache-Control": "no-store",
    "X-Content-Type-Options": "nosniff",
  },
  types: new Map([[".js", "text/javascript; charset=utf-8"], [".css", "text/css; charset=utf-8"], [".html", "text/html; charset=utf-8"]]),
};
const skip = t3Config.bin ? false : "Chromium not found in ~/.cache/ms-playwright";

const harnessHtml = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="color-scheme" content="light dark"><title>Checklist T3</title><link rel="stylesheet" href="/tokens.css"><link rel="stylesheet" href="/style.css"><link rel="stylesheet" href="/integrations.css"><link rel="stylesheet" href="/detail.css"><link rel="stylesheet" href="/rich.css"><script type="module" src="/__t3_harness.js"></script></head><body><p id="announcer" class="visually-hidden" role="status" aria-live="polite"></p><div id="shell" class="shell" data-view="detail"><main id="main" class="pane list-pane"><h1 id="main-heading">Tickets</h1><div id="list"></div></main><aside id="detail" class="pane detail-pane" aria-labelledby="detail-heading"><div class="pane-head"><button id="back" class="back" type="button">Back</button><h2 id="detail-heading" tabindex="-1">Details</h2></div><div id="detail-body"></div></aside></div></body></html>`;

const harnessJs = `
import {renderTicketDetail} from "/detail-ticket.js";
import {parseTestResults, renderTestResults} from "/test-results.js";

const now = "2026-12-26T18:00:00Z";
const fullKnown = ["owner_requests","life","canonical","closed_as","ended_at","readiness","has_brief","waits_for","holder","owner_can_start","release_hold","gates","can_complete","can_pick_up"];
const draftKnown = ["owner_requests","life","canonical","closed_as","readiness","has_brief"];
const closedKnown = ["owner_requests","life","canonical","closed_as","ended_at"];
const makeSummary = (overrides) => ({
  id: "task-1", project_id: "proj-demo", key: "CL-101", title: "Ticket title", revision: "5", status_name: "In progress", status_category: "active",
  readiness: "ready", priority: "high", kind: "work", epic_id: "epic-1", triage_id: "triage-1", actual_assignee: "Painter", planned_assignee: "Painter",
  tags: [{id: "t1", name: "UI"}], archived: false, updated_at: now, created_at: "2026-12-20T12:00:00Z", file_count: "2", ...overrides,
});
const richBrief = [
  "## Implementation notes", "", "See https://example.com/spec and **measured** limits below.", "",
  "| Viewport | Text scale | Overflow |", "| --- | --- | --- |", "| 320 px | 180% | 0 px |", "| 1280 px | 100% | 0 px |", "",
  "\`\`\`mermaid", "xychart-beta", "  title \\"Frame time (ms)\\"", "  x-axis [320px, 700px, 1280px]", "  y-axis \\"ms\\"", "  bar [6.2, 5.4, 4.1]", "\`\`\`", "",
  "\`\`\`js", "const wideLine = \\"0123456789\\".repeat(12);", "\`\`\`",
].join("\\n");
const chart20Brief = [
  "\`\`\`mermaid", "xychart-beta", "  title \\"20-series latency comparison\\"", "  x-axis [1, 2, 3]", "  y-axis \\"Latency (ms)\\"",
  ...Array.from({length: 20}, (_, i) => "  line [" + (10 + i * 0.4).toFixed(1) + ", " + (12 + i * 0.3).toFixed(1) + ", " + (14 + i * 0.2).toFixed(1) + "]"),
  "\`\`\`",
].join("\\n");
const draftStep = {as_of: now, known: draftKnown, owner_requests: "0", life: "open", canonical: null, closed_as: null, readiness: "draft", has_brief: true};
const states = {
  active: {
    summary: makeSummary({key: "CL-916", title: "Read a ticket on one shared page", status_name: "In progress", status_category: "active"}),
    brief: richBrief, acceptance: [{id: "a1", text: "Tables, charts and code fit 320 px without horizontal page scroll."}],
    evidence: {manifest_id: "sub-1", sha256: "a".repeat(64), acceptance_revision: "3"}, earlier_keys: ["CL-401"],
    step: {as_of: now, known: fullKnown, owner_requests: "0", life: "open", canonical: null, closed_as: null, readiness: "ready", has_brief: true, waits_for: null,
      holder: {name: "Painter", is_owner: false, phase: "implementation", last_sign_at: "2026-12-26T17:55:00Z", quiet_after: "2026-12-26T18:30:00Z", waiting: null, progress: "Running browser checks"},
      owner_can_start: false, release_hold: null, gates: {required: "1", open: "0", passed: "0", failed: "0"}, can_complete: false, can_pick_up: false},
  },
  chart20: {
    summary: makeSummary({key: "CL-916", title: "20-series chart readability check", status_name: "In progress", status_category: "active"}),
    brief: chart20Brief, acceptance: [{id: "a1", text: "All 20 direct labels stay legible with zero overlap."}], evidence: null, step: draftStep,
  },
  draft: {
    summary: makeSummary({key: "CL-917", title: "Draft ticket waiting for refinement", status_name: "Queued", status_category: "queued", readiness: "draft", actual_assignee: null, planned_assignee: null, priority: "normal", tags: []}),
    brief: "Initial outline ready for owner review.", acceptance: [{id: "a1", text: "Confirm scope before pickup."}], evidence: null, step: draftStep,
  },
  blocked: {
    summary: makeSummary({key: "CL-918", title: "Blocked on shared foundation contract", status_name: "Blocked", status_category: "blocked", priority: "urgent"}),
    brief: "Waiting on prerequisite CL-913 before landing.", acceptance: [{id: "a1", text: "Unblocks automatically when CL-913 finishes."}],
    evidence: {manifest_id: "sub-2", sha256: "b".repeat(64), acceptance_revision: "1"},
    step: {as_of: now, known: [...draftKnown, "waits_for"], owner_requests: "0", life: "open", canonical: null, closed_as: null, readiness: "ready", has_brief: true,
      waits_for: {id: "task-913", project_id: "proj-demo", key: "CL-913", title: "Lay the shared ground for ticket pages", status_name: "In progress", status_category: "active"}, waits_count: "1"},
  },
  done: {
    summary: makeSummary({key: "CL-919", title: "Completed layout verification pass", status_name: "Done", status_category: "done", actual_assignee: null, priority: "normal"}),
    brief: "Verified light and dark palettes at 320 px and 180% text.", acceptance: [{id: "a1", text: "All contrast checks >= 4.5:1."}],
    evidence: {manifest_id: "sub-3", sha256: "c".repeat(64), acceptance_revision: "2"},
    step: {as_of: now, known: closedKnown, owner_requests: "0", life: "closed", canonical: null, closed_as: "done", ended_at: "2026-12-24T12:00:00Z"},
  },
  canceled: {
    summary: makeSummary({key: "CL-920", title: "Retired legacy prototype path", status_name: "Canceled", status_category: "canceled", actual_assignee: null, priority: "low"}),
    brief: "Superseded by the unified shared page architecture.", acceptance: [], evidence: null,
    status_reason: {text: "Superseded \\u202Eby CL-916.", actor: "Owner", at: "2026-12-25T10:00:00Z"},
    step: {as_of: now, known: closedKnown, owner_requests: "0", life: "closed", canonical: null, closed_as: "canceled", ended_at: "2026-12-25T10:00:00Z"},
  },
  hostile: {
    summary: makeSummary({key: "CL-999", title: "<script>window.__pwn=1<\\/script> Hostile\\u202Etitle"}),
    brief: "<script>window.__pwn=2<\\/script><img src=x onerror='window.__pwn=3'>\\n\\n[bad](javascript:alert(1))\\n\\nhttps://example.com/ok\\u202Eevil",
    acceptance: [{id: "a1", text: "<svg onload='window.__pwn=4'></svg>"}], evidence: {manifest_id: "sub-9", sha256: "f".repeat(64), acceptance_revision: "1"}, step: draftStep,
  },
};

let metaOpen = false, briefSourceOpen = false, currentState = "active", desktopMode = false;
function paint() {
  const detail = states[currentState];
  document.getElementById("detail-heading").textContent = detail.summary.title.replace(/[\\p{Bidi_Control}\\0]/gu, "");
  document.getElementById("detail-body").replaceChildren(...renderTicketDetail(detail, {
    now, metaOpen, briefSourceOpen, segment: "ticket", host: desktopMode ? {available: true, can: () => true} : null,
    state: new Map(), facetName: k => (k === "epics" ? "Shared Tickets" : "Pass 42"),
    onSegment: () => {}, onNextStepAction: () => {}, onCopyUrl: () => {}, onCopyKey: () => {},
    onToggleMeta: v => { metaOpen = v; paint(); }, onToggleBriefSource: v => { briefSourceOpen = v; paint(); },
  }));
}
window.__t3 = {
  show(name, {desktop = false, scale = 1} = {}) {
    currentState = name; desktopMode = desktop; metaOpen = false; briefSourceOpen = false;
    document.documentElement.style.setProperty("--text-scale", String(scale)); paint(); return true;
  },
  measureChartLabels() {
    const rects = [...document.querySelectorAll("#detail-body text.chart-direct-label")].map(el => el.getBoundingClientRect()).sort((a, b) => a.top - b.top);
    let overlaps = 0, minGap = Infinity;
    for (let i = 1; i < rects.length; i += 1) { const gap = rects[i].top - rects[i - 1].bottom; if (gap < 0) overlaps += 1; if (gap < minGap) minGap = gap; }
    return {count: rects.length, overlaps, minGap: Number(minGap.toFixed(2))};
  },
  testDomParser() {
    const ok = parseTestResults('<test-run total="2" passed="1" failed="1"><test-case fullname="A &amp; B" result="Passed"/><test-case fullname="FailCase" result="Failed"/></test-run>');
    let doctypeRejected = false;
    try { parseTestResults('<!DOCTYPE test-run [<!ENTITY x SYSTEM "file:///etc/passwd">]><test-run total="0"/>'); } catch { doctypeRejected = true; }
    return {format: ok.format, total: ok.total, failed: ok.failed, failingNames: ok.failingNames, doctypeRejected, renderedText: renderTestResults(ok, {showFailures: true}).textContent};
  },
};
paint();
`;

function startServer() {
  return new Promise(resolve => {
    const server = createServer((req, res) => {
      const reqPath = new URL(req.url, "http://127.0.0.1").pathname, base = t3Config.headers;
      if (reqPath === "/__t3_harness.html") return res.writeHead(200, {...base, "Content-Type": t3Config.types.get(".html")}).end(harnessHtml);
      if (reqPath === "/__t3_harness.js") return res.writeHead(200, {...base, "Content-Type": t3Config.types.get(".js")}).end(harnessJs);
      if (!/^\/[A-Za-z0-9._-]+\.(js|css)$/.test(reqPath)) return res.writeHead(404, base).end();
      try { res.writeHead(200, {...base, "Content-Type": t3Config.types.get(path.extname(reqPath))}).end(fs.readFileSync(path.join(t3Config.root, reqPath.slice(1)))); }
      catch { res.writeHead(404, base).end(); }
    });
    server.listen(0, "127.0.0.1", () => resolve({server, origin: `http://127.0.0.1:${server.address().port}`}));
  });
}

function auditDetailContrast() {
  const parse = css => { const n = (css.match(/[\d.]+/g) ?? []).map(Number); return {r: n[0] ?? 0, g: n[1] ?? 0, b: n[2] ?? 0, a: n.length > 3 ? n[3] : 1}; };
  const lum = ({r, g, b}) => { const s = v => { const c = v / 255; return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4; }; return 0.2126 * s(r) + 0.7152 * s(g) + 0.0722 * s(b); };
  const bg = el => { for (let c = el; c; c = c.parentElement) { const ch = parse(getComputedStyle(c).backgroundColor); if (ch.a >= 0.98) return ch; } return parse(getComputedStyle(document.body).backgroundColor); };
  const weak = []; let min = Infinity;
  for (const el of document.querySelectorAll("#detail *")) {
    if (!el.checkVisibility() || el.closest(".visually-hidden, svg")) continue;
    const text = [...el.childNodes].filter(n => n.nodeType === 3).map(n => n.textContent.trim()).join(" ");
    if (!text) continue;
    const l1 = lum(parse(getComputedStyle(el).color)), l2 = lum(bg(el)), ratio = (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
    if (ratio < min) min = ratio;
    if (ratio < 4.5) weak.push(`${text.slice(0, 30)} (${ratio.toFixed(2)})`);
  }
  return {min, weak};
}

const session = {server: null, tab: null};
before(async () => {
  if (skip) return;
  const started = await startServer();
  session.server = started.server;
  session.tab = await Tab.open(t3Config.bin, {width: 1280, height: 900});
  await session.tab.send("Page.navigate", {url: `${started.origin}/__t3_harness.html`});
  await session.tab.until("t3 detail harness ready", () => Boolean(window.__t3));
});
after(async () => {
  if (session.tab) await session.tab.close();
  if (session.server) session.server.close();
});

async function verifyStateRoom(state, scheme, [width, height, scale], shotsDir, mins) {
  const {tab} = session;
  await tab.send("Emulation.setDeviceMetricsOverride", {width, height, deviceScaleFactor: 1, mobile: width <= 375});
  await tab.run((s, sc) => window.__t3.show(s, {scale: sc}), state, scale);
  const overflow = await tab.run(() => Math.max(document.scrollingElement.scrollWidth, innerWidth) - innerWidth);
  assert.ok(overflow <= 0, `${state} ${scheme} ${width}x${height}@${scale}: horizontal overflow ${overflow}px`);
  if (width === 1280 && scale === 1) {
    const contrast = await tab.run(auditDetailContrast);
    assert.deepEqual(contrast.weak, [], `${state} ${scheme}: weak contrast`);
    mins[scheme] = Math.min(mins[scheme], contrast.min);
    assert.doesNotMatch(await tab.run(() => document.getElementById("detail-body").innerText), /[0-9a-f]{64}/);
    if (shotsDir) fs.writeFileSync(path.join(shotsDir, `t3-${state}-${scheme}.png`), await tab.picture());
  }
  if (state === "active" && width === 320 && scale === 1.8) {
    const stepH = await tab.run(() => Math.round(document.querySelector(".detail-next-step").getBoundingClientRect().height));
    assert.ok(stepH < 220, `180% narrow Next Step box compact (got ${stepH}px)`);
    if (shotsDir) fs.writeFileSync(path.join(shotsDir, `t3-active-320-180-${scheme}.png`), await tab.picture());
  }
  if (state === "canceled" && width === 1280 && scale === 1) {
    assert.doesNotMatch(await tab.run(() => document.querySelector(".next-step-text").innerText), /[\u202A-\u202E\u2066-\u2069]/);
  }
}

test("all 5 ticket states pass light/dark >= 4.5:1 contrast, zero overflow at 320px/180%/200%, and hide hashes outside Details", {skip}, async t => {
  const {tab} = session, shotsDir = process.env.CHECKLIST_T3_SHOTS_DIR;
  if (shotsDir) fs.mkdirSync(shotsDir, {recursive: true});
  const rooms = [[1280, 900, 1], [320, 640, 1], [320, 640, 1.8], [640, 450, 1], [900, 650, 1.8], [1100, 740, 1.8]], mins = {light: Infinity, dark: Infinity};
  for (const state of ["active", "draft", "blocked", "done", "canceled"]) {
    for (const scheme of ["light", "dark"]) {
      await tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: scheme}]});
      for (const room of rooms) await verifyStateRoom(state, scheme, room, shotsDir, mins);
    }
  }
  assert.deepEqual(tab.problems, []);
  t.diagnostic(`Chromium 5 states x ${rooms.length} rooms x light/dark OK; min contrast ${mins.light.toFixed(2)} light, ${mins.dark.toFixed(2)} dark`);
});

test("20-series chart zero overlap, hostile XSS/bidi, interactive disclosures and real DOMParser pass in Chromium", {skip}, async t => {
  const {tab} = session, shotsDir = process.env.CHECKLIST_T3_SHOTS_DIR;
  await tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: "light"}]});
  await tab.send("Emulation.setDeviceMetricsOverride", {width: 1280, height: 900, deviceScaleFactor: 1, mobile: false});
  await tab.run(() => window.__t3.show("chart20"));
  const labels = await tab.run(() => window.__t3.measureChartLabels());
  assert.deepEqual([labels.count, labels.overlaps], [20, 0]);
  if (shotsDir) { fs.mkdirSync(shotsDir, {recursive: true}); fs.writeFileSync(path.join(shotsDir, "chromium-20.png"), await tab.picture()); }
  await tab.run(() => window.__t3.show("hostile"));
  assert.deepEqual(await tab.run(() => ({
    pwn: window.__pwn ?? null, scripts: document.querySelectorAll("#detail-body script").length,
    jsLinks: [...document.querySelectorAll("#detail-body a")].filter(a => /^javascript:/i.test(a.getAttribute("href") ?? "")).length,
    hasBidi: /[\u202A-\u202E\u2066-\u2069]/.test(document.getElementById("detail").innerText),
  })), {pwn: null, scripts: 0, jsLinks: 0, hasBidi: false});
  await tab.run(() => window.__t3.show("active"));
  assert.deepEqual(await tab.run(() => {
    document.querySelector(".rich-toggle").click();
    const tablesAfter = document.querySelectorAll(".rich-chart table").length;
    document.querySelector("[data-key='detail:meta']").click();
    return {tablesAfter, hasHashAfterExpand: /[0-9a-f]{64}/.test(document.getElementById("detail-body").innerText)};
  }), {tablesAfter: 1, hasHashAfterExpand: true});
  const parsed = await tab.run(() => window.__t3.testDomParser());
  assert.deepEqual([parsed.format, parsed.total, parsed.failed, parsed.doctypeRejected, parsed.failingNames], ["NUnit XML", 2, 1, true, ["FailCase"]]);
  assert.deepEqual(tab.problems, []);
  t.diagnostic(`Chromium 20-series minGap=${labels.minGap}px, overlaps=0`);
});
