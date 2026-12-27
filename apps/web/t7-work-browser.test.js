/* Real Chromium browser layout, contrast (>= 4.5:1), 320px/180% text/200% zoom, XSS/CSP, canary & disclosure tests for CL-864 T7. */
import {mkdirSync, readFileSync, writeFileSync} from "node:fs";
import {createServer} from "node:http";
import {after, before, test} from "node:test";
import assert from "node:assert/strict";
import path from "node:path";
import {fileURLToPath} from "node:url";
import {findBrowser, Tab} from "./testing/browser.js";

const dir = path.dirname(fileURLToPath(import.meta.url));
const chromiumPath = findBrowser();
const skipReason = chromiumPath ? false : "Chromium unavailable";
const strictHeaders = {
  "Content-Security-Policy": "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'",
  "Cache-Control": "no-store",
  "X-Content-Type-Options": "nosniff",
};

const harnessHtml = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><meta name="color-scheme" content="light dark"><title>Checklist T7 Work</title><link rel="stylesheet" href="/tokens.css"><link rel="stylesheet" href="/style.css"><link rel="stylesheet" href="/work.css"><script type="module" src="/__t7_harness.js"></script></head><body><div id="shell" class="shell" data-view="detail"><aside id="detail" class="pane detail-pane" aria-labelledby="detail-heading"><div class="pane-head"><h2 id="detail-heading" tabindex="-1">Work panel</h2></div><div id="detail-body"></div></aside></div></body></html>`;

const harnessJs = `
import {renderWorkPanel} from "/detail-work.js";

const canary = "deadbeef0123456789abcdef0123456789abcdef0123456789abcdefdeadbeef";
const shaA = "a".repeat(64);
const now = "2026-12-26T18:45:00Z";
const handle = "0123456789abcdef0123456789abcdef";

const submissions = {
  rows: [
    {id: "sub-1", is_current: true, kind: "files", author: "Painter", created_at: "2026-12-26T17:30:00Z", file_count: "2", check_count: "2", has_playtest: true},
    {id: "sub-0", is_current: false, kind: "decision", author: "Owner", created_at: "2026-12-26T16:10:00Z", file_count: "0", check_count: "1", has_playtest: false},
  ],
};
const detailsBySub = {
  "sub-1": {
    summary: submissions.rows[0],
    decision: {text: "Measured 320 px and 180% text with zero horizontal overflow.", actor: "Painter", at: "2026-12-26T17:30:00Z"},
    files: [
      {attachment_id: "att-1", name: "layout-results.xml", version: "1", sha256: shaA, availability: "available", role: "log", claim_token: canary},
      {attachment_id: "att-2", name: "old-capture.png", version: "2", sha256: shaA, availability: "cleaned", role: "screenshot"},
    ],
    checks: [
      {name: "chromium-320px-layout", result: "passed", detail: "0 horizontal overflow across 1,500 rows"},
      {name: "webkit-180pct-text", result: "passed", detail: "Anchor delta 0 px"},
    ],
    measures: [
      {name: "first_page_ms", unit: "ms", before: "4.2", after: "2.9", limit: "16.0"},
      {name: "frame_p95_ms", unit: "ms", before: "12.5", after: "8.4", limit: "16.6"},
    ],
    playtest: {scenario: "Scroll 1,500 tickets", build: "web-2026-12-26", version: "1.0.0", platform: "macOS-WebKit", files: []},
    sources: [{id: "src-1", submission_id: "sub-1", state: "completed", kind: "git_capture", result: "clean", facts: [{name: "Commit", value: "b5a4fb43"}]}],
    facts: [{name: "Manifest ID", value: "sub-1"}, {name: "SHA-256", value: shaA}],
  },
  "sub-0": {
    summary: submissions.rows[1],
    decision: {text: "Earlier recorded owner decision.", actor: "Owner", at: "2026-12-26T16:10:00Z"},
    files: [], checks: [], measures: [], playtest: null, sources: [], facts: [{name: "Manifest ID", value: "sub-0"}],
  },
};

const baseData = {
  detail: {
    summary: {id: "task-1", project_id: "proj-demo", key: "CL-920", title: "Owner work and reviews", revision: "5", status_category: "active"},
    pending_rules: "10",
    requirements: {checks: ["Verify zero claim credential leakage", "Verify 320 px layout"], reject_bar: "Any credential leak rejects.", required_evidence: ["test"]},
    step: {as_of: now, known: ["owner_requests", "holder", "owner_can_start", "can_complete"], owner_requests: "0", first_request_id: "req-1",
      holder: {name: "Owner", is_owner: true, phase: "implementation", quiet_after: "2026-12-26T18:30:00Z"}, owner_can_start: false, release_hold: null, can_complete: false},
  },
  health: {
    task_id: "task-1", project_id: "proj-demo",
    warnings: [{text: "Active wait approaches planned window", actor: null, at: "2026-12-26T17:46:00Z"}],
    wait: {text: "Waiting for capture window", actor: "Painter", at: "2026-12-26T17:40:00Z"},
    wait_due_at: "2026-12-26T18:15:00Z", check_open: false, last_sign_at: "2026-12-26T17:45:00Z", quiet_after: "2026-12-26T18:30:00Z",
    conversations: [
      {label: "Painter", provider: "claude", role: "implementer", lifecycle: "active", observation: "observed", claim_token: canary},
      {label: "Scout", provider: "gemini", role: "reviewer", lifecycle: "ended", observation: "unknown"},
      {label: null, provider: "codex", role: "reviewer", lifecycle: "ended", observation: "confirmed_closed"},
    ],
  },
  attempts: {rows: [
    {id: "att-1", phase: "implementation", state: "active", holder: "Owner", provider: "gemini", is_owner: true, is_current: true,
      checkpoint: "Verified T7 web and Mac panels", started_at: "2026-12-26T16:15:00Z", claim_token: canary},
    {id: "att-0", phase: "implementation", state: "released", holder: "EarlierBot", provider: "codex", is_owner: false, is_current: false,
      outcome: "released", ended_at: "2026-12-26T15:00:00Z"},
  ]},
  review: {rows: [
    {kind: "gate", id: "gate-1", project_id: "proj-demo", task_id: "task-1", gate: "review", state: "blocked", verdict: "reject",
      verdict_id: "v-1", reviewer: "Auditor", rationale: "Check 320 px wrapping.", report: "Tested Chromium & WebKit.", manifest_id: "sub-1", sha256: shaA, is_current: true},
    {kind: "finding", id: "find-1", project_id: "proj-demo", task_id: "task-1", request_id: "gate-1",
      parent_gate: {id: "gate-1", project_id: "proj-demo", task_id: "task-1", gate: "review", manifest_id: "sub-1", sha256: shaA},
      severity: "high", disposition: "open", text: "Badge wraps on narrow viewport."},
  ]},
  sources: {rows: [{id: "src-standalone", submission_id: null, state: "completed", kind: "check_run", result: "passed", facts: [{name: "Suite", value: "smoke"}]}]},
};

let desktopMode = true, selectedSub = "sub-1", hostile = false;
const expanded = new Set();
const desktopHost = {available: true, can: () => true, ask: async () => ({ok: true})};

function paint() {
  const data = hostile ? {
    ...baseData,
    attempts: {rows: [{id: "a1", phase: "implementation", state: "active", holder: "<script>window.__pwn=1</script>Evil\\u202E",
      checkpoint: "<img src=x onerror='window.__pwn=2'>", is_current: true, claim_token: canary}]},
  } : baseData;
  const node = renderWorkPanel({
    ...data, submissions, submission: detailsBySub[selectedSub], selectedSubmissionId: selectedSub,
    host: desktopMode ? desktopHost : null, handles: {files: new Map([["att-1", handle]])},
    now, canCodexDraft: true, expanded,
    onToggle: (k, next) => { if (next) expanded.add(k); else expanded.delete(k); paint(); },
    onSelectSubmission: id => { selectedSub = id; paint(); },
  });
  document.getElementById("detail-body").replaceChildren(node);
}

window.__t7 = {
  show({desktop = true, scale = 1, isHostile = false} = {}) {
    desktopMode = desktop; hostile = isHostile; selectedSub = "sub-1"; expanded.clear();
    document.documentElement.style.setProperty("--text-scale", String(scale));
    paint();
    return true;
  },
  canary,
};
paint();
`;

function startServer() {
  const mimeFor = name => (name.endsWith(".css") ? "text/css; charset=utf-8" : "text/javascript; charset=utf-8");
  return new Promise(resolve => {
    const srv = createServer((req, res) => {
      const route = new URL(req.url, "http://127.0.0.1").pathname;
      if (route === "/__t7_harness.html") return res.writeHead(200, {...strictHeaders, "Content-Type": "text/html; charset=utf-8"}).end(harnessHtml);
      if (route === "/__t7_harness.js") return res.writeHead(200, {...strictHeaders, "Content-Type": "text/javascript; charset=utf-8"}).end(harnessJs);
      if (!/^\/[A-Za-z0-9._-]+\.(js|css)$/.test(route)) return res.writeHead(404, strictHeaders).end();
      try {
        const bytes = readFileSync(path.join(dir, route.slice(1)));
        res.writeHead(200, {...strictHeaders, "Content-Type": mimeFor(route)}).end(bytes);
      } catch { res.writeHead(404, strictHeaders).end(); }
    });
    srv.listen(0, "127.0.0.1", () => resolve({server: srv, origin: `http://127.0.0.1:${srv.address().port}`}));
  });
}

function measureWorkContrasts() {
  const ctx = document.createElement("canvas").getContext("2d", {willReadFrequently: true});
  const sample = css => { ctx.clearRect(0, 0, 1, 1); ctx.fillStyle = css; ctx.fillRect(0, 0, 1, 1); return ctx.getImageData(0, 0, 1, 1).data; };
  const relLum = css => {
    const px = sample(css);
    const ch = i => { const u = px[i] / 255; return u <= 0.04045 ? u / 12.92 : ((u + 0.055) / 1.055) ** 2.4; };
    return 0.2126 * ch(0) + 0.7152 * ch(1) + 0.0722 * ch(2);
  };
  const surfaceColor = el => {
    for (let cur = el; cur; cur = cur.parentElement) {
      const bg = getComputedStyle(cur).backgroundColor;
      if (sample(bg)[3] > 250) return bg;
    }
    return getComputedStyle(document.body).backgroundColor;
  };
  const failing = [];
  let lowest = Infinity;
  for (const el of document.querySelectorAll("#detail *")) {
    const label = [...el.childNodes].filter(n => n.nodeType === Node.TEXT_NODE).map(n => n.textContent.trim()).join(" ");
    if (!label || !el.checkVisibility() || el.closest(".visually-hidden, svg")) continue;
    const fgLum = relLum(getComputedStyle(el).color);
    const bgLum = relLum(surfaceColor(el));
    const ratio = (Math.max(fgLum, bgLum) + 0.05) / (Math.min(fgLum, bgLum) + 0.05);
    if (ratio < lowest) lowest = ratio;
    if (ratio < 4.5) failing.push(`${label.slice(0, 30)} (${ratio.toFixed(2)})`);
  }
  return {min: lowest, weak: failing};
}

let server, origin, tab;
before(async () => {
  if (skipReason) return;
  ({server, origin} = await startServer());
  tab = await Tab.open(chromiumPath, {width: 1280, height: 900});
  await tab.send("Page.navigate", {url: `${origin}/__t7_harness.html`});
  await tab.until("harness ready", () => Boolean(window.__t7));
});
after(async () => { await tab?.close(); server?.close(); });

async function checkRoom(desktop, scheme, [width, height, scale], shotsDir, mins) {
  await tab.send("Emulation.setDeviceMetricsOverride", {width, height, deviceScaleFactor: 1, mobile: width <= 375});
  await tab.run((d, sc) => window.__t7.show({desktop: d, scale: sc}), desktop, scale);
  const overflow = await tab.run(() => Math.max(document.scrollingElement.scrollWidth, innerWidth) - innerWidth);
  assert.ok(overflow <= 0, `desktop=${desktop} ${scheme} ${width}x${height}@${scale}: overflow ${overflow}px`);
  if (width === 1280 && scale === 1) {
    const contrast = await tab.run(measureWorkContrasts);
    assert.deepEqual(contrast.weak, [], `desktop=${desktop} ${scheme}: weak contrast`);
    mins[scheme] = Math.min(mins[scheme], contrast.min);
    const check = await tab.run(() => {
      const text = document.getElementById("detail-body").innerText;
      return {hasHash: /[0-9a-f]{64}/i.test(text), hasCanary: text.includes(window.__t7.canary), hasT3: /Start in T3|Open in T3/i.test(text)};
    });
    assert.deepEqual(check, {hasHash: false, hasCanary: false, hasT3: false});
    if (shotsDir && desktop) writeFileSync(path.join(shotsDir, `t7-work-${scheme}.png`), await tab.picture());
  }
  if (shotsDir && desktop && width === 320 && scale === 1.8) {
    writeFileSync(path.join(shotsDir, `t7-work-320-180-${scheme}.png`), await tab.picture());
  }
}

test("Work panel passes light/dark >= 4.5:1 contrast, 0px overflow at 320px/180%/200%, zero hash/canary leaks, and no Start/Open in T3", {skip: skipReason}, async t => {
  const shotsDir = process.env.CHECKLIST_T7_SHOTS_DIR;
  if (shotsDir) mkdirSync(shotsDir, {recursive: true});
  const rooms = [[1280, 900, 1], [320, 640, 1], [320, 640, 1.8], [640, 450, 1]];
  const mins = {light: Infinity, dark: Infinity};
  for (const desktop of [true, false]) {
    for (const scheme of ["light", "dark"]) {
      await tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: scheme}]});
      for (const room of rooms) await checkRoom(desktop, scheme, room, shotsDir, mins);
    }
  }
  assert.deepEqual(tab.problems, [], "zero CSP or runtime exceptions");
  t.diagnostic(`Chromium T7 light/dark OK; min contrast ${mins.light.toFixed(2)} light, ${mins.dark.toFixed(2)} dark`);
});

test("Work panel neutralizes hostile XSS/bidi, switches submissions, and reveals hashes only inside Verification info", {skip: skipReason}, async () => {
  await tab.send("Emulation.setDeviceMetricsOverride", {width: 1280, height: 900, deviceScaleFactor: 1, mobile: false});
  await tab.run(() => window.__t7.show({desktop: true, isHostile: true}));
  const xss = await tab.run(() => ({
    pwn: window.__pwn ?? null,
    scripts: document.querySelectorAll("#detail-body script").length,
    hasBidi: /[\u202A-\u202E\u2066-\u2069]/.test(document.getElementById("detail-body").innerText),
    hasCanary: document.getElementById("detail-body").innerText.includes(window.__t7.canary),
  }));
  assert.deepEqual(xss, {pwn: null, scripts: 0, hasBidi: false, hasCanary: false});

  await tab.run(() => window.__t7.show({desktop: true, isHostile: false}));
  const switched = await tab.run(() => {
    document.querySelector("[data-key='work:sub-facts:sub-1']").click();
    const hashAfterOpen = /[0-9a-f]{64}/i.test(document.getElementById("detail-body").innerText);
    document.querySelector("[data-key='work:sub:sub-0']").click();
    const earlierShown = document.getElementById("detail-body").innerText.includes("Earlier recorded owner decision.");
    document.querySelector("[data-key='work:all-sources']").click();
    const standaloneShown = document.getElementById("detail-body").innerText.includes("Without a submission");
    return {hashAfterOpen, earlierShown, standaloneShown};
  });
  assert.deepEqual(switched, {hashAfterOpen: true, earlierShown: true, standaloneShown: true});
  assert.deepEqual(tab.problems, []);
});
