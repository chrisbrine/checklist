/* Real Chromium layout, WCAG >= 4.5:1 light/dark contrast, zero overflow (320px/180%/200%) & 44px target checks (CL-864 T5). */
import {after, before, test} from "node:test";
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {createServer} from "node:http";
import {dirname, extname, join} from "node:path";
import {fileURLToPath} from "node:url";
import {findBrowser, Tab} from "./testing/browser.js";

const appDir = dirname(fileURLToPath(import.meta.url));
const chromium = findBrowser();
const skip = chromium ? false : "Chromium binary missing";
const policyHeaders = Object.freeze({
  "Cache-Control": "no-store",
  "X-Content-Type-Options": "nosniff",
  "Content-Security-Policy": [
    "default-src 'self'", "script-src 'self'", "style-src 'self'", "img-src 'self'",
    "object-src 'none'", "base-uri 'none'", "frame-ancestors 'none'",
  ].join("; "),
});
const typesByExt = new Map([
  [".html", "text/html; charset=utf-8"],
  [".js", "text/javascript; charset=utf-8"],
  [".css", "text/css; charset=utf-8"],
]);

const pageDocument = [
  "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">",
  "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">",
  "<meta name=\"color-scheme\" content=\"light dark\"><title>CL-918 T5</title>",
  "<link rel=\"stylesheet\" href=\"/tokens.css\"><link rel=\"stylesheet\" href=\"/style.css\">",
  "<link rel=\"stylesheet\" href=\"/edit.css\"><script type=\"module\" src=\"/__t5_harness.js\"></script>",
  "</head><body><div id=\"shell\" class=\"shell\" data-view=\"detail\">",
  "<main id=\"main\" class=\"pane list-pane\"><div id=\"toolbar-slot\"></div></main>",
  "<aside id=\"detail\" class=\"pane detail-pane\" aria-label=\"Ticket details\">",
  "<h2 id=\"detail-heading\">Change a ticket in two presses</h2><div id=\"detail-body\"></div>",
  "</aside></div></body></html>",
].join("");

const harnessJs = `
import {renderBrowserEditNotice, renderFactEditBar, renderNewTicketTrigger, renderTicketEditActions} from "/detail-edit.js";
import {TicketHost} from "/ticket-intents.js";

const sent = [];
const desktopPort = {
  version: 1, modifier: "⌘", capabilities: ["ticket_change", "ticket_form", "new_ticket"],
  request: async (kind, payload) => { sent.push({kind, payload}); return {}; },
};
const samples = {
  draft: {
    id: "task-1", project_id: "proj-demo", key: "CL-918", title: "Change a ticket in two presses", revision: "5",
    status_name: "Queued", status_category: "queued", readiness: "draft", priority: "urgent",
    actual_assignee: null, planned_assignee: null, epic_id: null, epic_name: "", tags: [], archived: false, trashed: false,
  },
  populated: {
    id: "task-2", project_id: "proj-demo", key: "CL-919", title: "VeryLongUnbrokenTicketFactLabelForNarrowViewportTesting", revision: "9",
    status_name: "Blocked", status_category: "blocked", readiness: "ready", priority: "high",
    actual_assignee: "Gemini-Worker-Alpha", planned_assignee: "Gemini-Worker-Alpha", epic_id: "epic-1",
    epic_name: "Pass 42 · Shared Ticket Pages", tags: [{id: "t1", name: "Accessibility"}, {id: "t2", name: "Security"}],
    archived: false, trashed: false,
  },
  trashed: {
    id: "task-3", project_id: "proj-demo", key: "CL-199", title: "Trashed ticket", revision: "2",
    status_name: "Canceled", status_category: "canceled", readiness: "ready", priority: "low",
    actual_assignee: null, planned_assignee: null, epic_id: null, epic_name: "", tags: [], archived: false, trashed: true,
  },
};

function paint({sample = "draft", desktop = true, scale = 1} = {}) {
  sent.length = 0;
  document.documentElement.style.setProperty("--text-scale", String(scale));
  const host = new TicketHost(desktop ? {__checklistHost: desktopPort} : {});
  const summary = samples[sample];
  const newBtn = renderNewTicketTrigger({host, projectId: summary.project_id, epicId: summary.epic_id});
  document.getElementById("toolbar-slot").replaceChildren(...[newBtn].filter(Boolean));
  const nodes = [
    renderFactEditBar(summary, {host, epicName: summary.epic_name}),
    renderTicketEditActions(summary, {host}),
    renderBrowserEditNotice(host),
    desktop ? renderNewTicketTrigger({host, projectId: summary.project_id, epicId: summary.epic_id}) : null,
  ].filter(Boolean);
  document.getElementById("detail-body").replaceChildren(...nodes);
  return true;
}

window.__t5 = {paint, sent: () => sent.slice()};
paint();
`;

async function listenLocal() {
  const virtual = new Map([
    ["/__t5_harness.html", {body: pageDocument, type: typesByExt.get(".html")}],
    ["/__t5_harness.js", {body: harnessJs, type: typesByExt.get(".js")}],
  ]);
  const httpServer = createServer((req, res) => {
    const pathname = new URL(req.url, "http://127.0.0.1").pathname;
    const hit = virtual.get(pathname);
    if (hit) {
      res.writeHead(200, {...policyHeaders, "Content-Type": hit.type}).end(hit.body);
      return;
    }
    const contentType = typesByExt.get(extname(pathname));
    if (!contentType || !/^\/[A-Za-z0-9._-]+$/.test(pathname)) {
      res.writeHead(404, policyHeaders).end();
      return;
    }
    try {
      res.writeHead(200, {...policyHeaders, "Content-Type": contentType}).end(readFileSync(join(appDir, pathname.slice(1))));
    } catch {
      res.writeHead(404, policyHeaders).end();
    }
  });
  await new Promise(done => httpServer.listen(0, "127.0.0.1", done));
  return {httpServer, baseUrl: `http://127.0.0.1:${httpServer.address().port}`};
}

function checkContrastInPage() {
  const ctx = document.createElement("canvas").getContext("2d", {willReadFrequently: true});
  const sampleRgba = css => {
    ctx.clearRect(0, 0, 1, 1);
    ctx.fillStyle = css;
    ctx.fillRect(0, 0, 1, 1);
    return Array.from(ctx.getImageData(0, 0, 1, 1).data);
  };
  const channel = byte => {
    const s = byte / 255;
    return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };
  const luminance = css => {
    const [r, g, b] = sampleRgba(css);
    return 0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);
  };
  const surfaceColor = el => {
    let cur = el;
    while (cur) {
      const bg = getComputedStyle(cur).backgroundColor;
      if (sampleRgba(bg)[3] > 250) return bg;
      cur = cur.parentElement;
    }
    return getComputedStyle(document.body).backgroundColor;
  };
  const failures = [];
  let lowest = Infinity;
  for (const el of document.querySelectorAll("#detail-body *")) {
    if (!el.checkVisibility() || el.closest(".visually-hidden, svg")) continue;
    const text = Array.from(el.childNodes, n => (n.nodeType === Node.TEXT_NODE ? n.textContent.trim() : "")).filter(Boolean).join(" ");
    if (!text) continue;
    const fgLum = luminance(getComputedStyle(el).color);
    const bgLum = luminance(surfaceColor(el));
    const ratio = (Math.max(fgLum, bgLum) + 0.05) / (Math.min(fgLum, bgLum) + 0.05);
    lowest = Math.min(lowest, ratio);
    if (ratio < 4.5) failures.push(`${text.slice(0, 30)} (${ratio.toFixed(2)})`);
  }
  return {lowest, failures};
}

let httpServer, baseUrl, tab;
before(async () => {
  if (skip) return;
  ({httpServer, baseUrl} = await listenLocal());
  tab = await Tab.open(chromium, {width: 1280, height: 900});
  await tab.send("Page.navigate", {url: `${baseUrl}/__t5_harness.html`});
  await tab.until("t5 harness ready", () => Boolean(window.__t5));
});
after(async () => { await tab?.close(); httpServer?.close(); });

test("T5 edit triggers pass >= 4.5:1 contrast in light/dark and zero overflow at 320px/180%/200%", {skip}, async t => {
  const viewports = [
    {width: 1280, height: 900, scale: 1},
    {width: 320, height: 640, scale: 1},
    {width: 320, height: 640, scale: 1.8},
    {width: 640, height: 450, scale: 1},
  ];
  const mins = {light: Infinity, dark: Infinity};
  for (const scheme of ["light", "dark"]) {
    await tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: scheme}]});
    for (const sample of ["draft", "populated", "trashed"]) {
      for (const desktop of [true, false]) {
        for (const {width, height, scale} of viewports) {
          await tab.send("Emulation.setDeviceMetricsOverride", {width, height, deviceScaleFactor: 1, mobile: width <= 375});
          await tab.run((s, d, sc) => window.__t5.paint({sample: s, desktop: d, scale: sc}), sample, desktop, scale);
          const overflow = await tab.run(() => Math.max(document.scrollingElement.scrollWidth, innerWidth) - innerWidth);
          assert.ok(overflow <= 0, `${sample} desktop=${desktop} ${scheme} ${width}@${scale}: overflow ${overflow}px`);
          if (width === 1280 && scale === 1) {
            const {lowest, failures} = await tab.run(checkContrastInPage);
            assert.deepEqual(failures, [], `${sample} desktop=${desktop} ${scheme}: weak contrast`);
            mins[scheme] = Math.min(mins[scheme], lowest);
          }
          if (width === 320 && scale === 1 && desktop && sample !== "trashed") {
            const smallTargets = await tab.run(() => Array.from(document.querySelectorAll("#detail-body button"))
              .map(b => ({key: b.dataset.key, w: b.getBoundingClientRect().width, h: b.getBoundingClientRect().height}))
              .filter(r => r.w < 44 || r.h < 44));
            assert.deepEqual(smallTargets, [], `${sample} 320px targets < 44px`);
          }
        }
      }
    }
  }
  assert.deepEqual(tab.problems, [], "zero CSP or runtime exceptions");
  t.diagnostic(`Chromium T5 contrast OK: min ${mins.light.toFixed(2)} light, ${mins.dark.toFixed(2)} dark; 0px overflow at 320px/180%`);
});

test("clicking fact-line triggers and New Ticket in Chromium dispatches exact intents with real viewport anchors", {skip}, async () => {
  await tab.send("Emulation.setDeviceMetricsOverride", {width: 1280, height: 900, deviceScaleFactor: 1, mobile: false});
  await tab.run(() => window.__t5.paint({sample: "draft", desktop: true, scale: 1}));
  const sent = await tab.run(() => {
    for (const sel of ["[data-key='edit-fact:status']", "[data-key='edit-fact:priority']", "[data-key='edit-form:archive']", "#detail-body [data-key='edit:new-ticket']"]) {
      document.querySelector(sel).click();
    }
    return window.__t5.sent();
  });
  assert.equal(sent.length, 4);
  assert.deepEqual(sent.map(s => s.kind), ["ticket_change", "ticket_change", "ticket_form", "new_ticket"]);
  const anchor = JSON.parse(sent[0].payload.anchor);
  assert.ok(anchor.width > 0 && anchor.height > 0, `expected real rendered anchor: ${JSON.stringify(anchor)}`);
  assert.deepEqual(tab.problems, []);
});
