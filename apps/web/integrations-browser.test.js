/* Rendered headless Chromium layout check for long source badges and responsive integration styles (CL-757 #9). */
import assert from "node:assert/strict";
import {test} from "node:test";
import {Tab, findBrowser} from "./testing/browser.js";
import {project, servePage} from "./testing/take-server.js";
import {packageDirectory} from "./testing/web-core.js";

const browser = findBrowser();
const pkg = packageDirectory();
const skip = !browser ? "no Chromium browser available" : !pkg ? "run apps/web/build.sh first" : false;

function ticketUnit(id, key, source) {
  return {
    kind: "ticket",
    ticket: {
      id, project_id: project, key, title: "Crash opening daily puzzle with very long Sentry identifier",
      revision: "1", status_id: "st-q", status_name: "Queued", status_category: "queued",
      kind: "bug", readiness: "draft", priority: "high", epic_id: null, triage_id: null,
      planned_assignee: null, actual_assignee: null, waiting_for_resource: null,
      active_progress: null, active_progress_truncated: null, archived: false,
      updated_at: "2026-12-26T16:10:00Z", order: "1",
      tags: [{id: "tag-1", name: "bug", color: null}, ...(source ? [{id: "tag-2", name: `source:${source.provider_id}`, color: null}] : [])],
      source,
    },
  };
}

const longSource = {
  provider_id: "sentry", provider_name: "Sentry", category: "error_monitor",
  short_ref: "ACME-CUSTOMER-FRONTEND-PRODUCTION-WEB-9C2F",
  external_key: "ACME-CUSTOMER-FRONTEND-PRODUCTION-WEB-9C2F",
  normalized_state: "open", state_label: "Unresolved",
  observed_at: "2026-12-26T16:10:00Z", more_count: 2, update_failed: false,
};
const shortSource = {
  provider_id: "github", provider_name: "GitHub", category: "code_host",
  short_ref: "#42", external_key: "acme/sudoku#42", normalized_state: "open", state_label: "Open",
  observed_at: "2026-12-26T16:10:00Z", more_count: 0, update_failed: false,
};

async function checkViewport(tab, width, height, textScale = 1) {
  await tab.send("Emulation.setDeviceMetricsOverride", {width, height, deviceScaleFactor: 1, mobile: width <= 430});
  return tab.run(scale => {
    document.documentElement.style.setProperty("--text-scale", String(scale));
    void document.body.offsetHeight;
    const rows = [...document.querySelectorAll(".row.ticket")];
    const [baseline, shortRow, longRow] = rows.map(row => row.getBoundingClientRect().height);
    const badgeText = rows[2]?.querySelector(".ext-row-badge-text");
    const doc = document.documentElement;
    return {
      overflow: doc.scrollWidth - doc.clientWidth,
      baseline, shortRow, longRow,
      badgeFound: Boolean(badgeText),
      badgeScroll: badgeText?.scrollWidth ?? 0,
      badgeClient: badgeText?.clientWidth ?? 0,
      metaText: rows[2]?.querySelector(".meta")?.textContent ?? "",
    };
  }, textScale);
}

test("long source badge keeps baseline row height and zero sideways overflow at 320/720/1100 px and 100%/200% text", {skip}, async t => {
  const server = await servePage(pkg, new Map());
  t.after(() => server.close());
  server.state.units = [
    ticketUnit("t-base", "SH-402", null),
    ticketUnit("t-short", "SH-403", shortSource),
    ticketUnit("t-long", "SH-404", longSource),
  ];

  const tab = await Tab.open(browser, {width: 320, height: 700});
  t.after(() => tab.close());
  await tab.send("Page.navigate", {url: server.origin + "/#surface=all"});
  await tab.until("long source badge row", () => document.querySelectorAll(".row.ticket").length === 3);

  for (const [w, h, scale] of [[320, 700, 1], [720, 700, 1], [1100, 740, 1], [320, 700, 2], [720, 700, 2], [1100, 740, 2]]) {
    const res = await checkViewport(tab, w, h, scale);
    assert.equal(res.badgeFound, true);
    assert.equal(res.overflow, 0, `expected 0 px overflow at ${w}x${h} (scale ${scale}), got ${res.overflow} px`);
    assert.ok(res.longRow <= res.baseline + 1, `long badge row grew height at ${w}x${h} (scale ${scale}): ${res.longRow} vs ${res.baseline}`);
    assert.ok(res.shortRow <= res.baseline + 1, `short badge row grew height at ${w}x${h} (scale ${scale}): ${res.shortRow} vs ${res.baseline}`);
    if (w === 320 && scale === 1) {
      assert.ok(res.badgeScroll > res.badgeClient, "long badge actually truncates with ellipsis at 320 px");
      assert.doesNotMatch(res.metaText, /source:sentry/);
    }
  }
  assert.deepEqual(tab.problems, [], "no runtime or CSP errors");
});
