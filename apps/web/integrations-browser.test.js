/* Rendered headless Chromium layout check for long source badges and responsive integration styles (CL-757 #9). */
import assert from "node:assert/strict";
import {test} from "node:test";
import {Tab, findBrowser} from "./testing/browser.js";
import {project, servePage} from "./testing/take-server.js";
import {packageDirectory} from "./testing/web-core.js";

const browser = findBrowser();
const pkg = packageDirectory();
const skip = !browser ? "no Chromium browser available" : !pkg ? "run apps/web/build.sh first" : false;

function longBadgeUnit() {
  return {
    kind: "ticket",
    ticket: {
      id: "t-long-badge", project_id: project, key: "SH-404", title: "Crash opening daily puzzle with very long Sentry identifier",
      revision: "1", status_id: "st-q", status_name: "Queued", status_category: "queued",
      kind: "bug", readiness: "draft", priority: "high", epic_id: null, triage_id: null,
      planned_assignee: null, actual_assignee: null, waiting_for_resource: null,
      active_progress: null, active_progress_truncated: null, archived: false,
      updated_at: "2026-12-26T16:10:00Z", order: "1",
      tags: [{id: "tag-1", name: "bug", color: null}, {id: "tag-2", name: "source:sentry", color: null}],
      source: {
        provider_id: "sentry", provider_name: "Sentry", category: "error_monitor",
        short_ref: "ACME-CUSTOMER-FRONTEND-PRODUCTION-WEB-9C2F",
        external_key: "ACME-CUSTOMER-FRONTEND-PRODUCTION-WEB-9C2F",
        normalized_state: "open", state_label: "Unresolved",
        observed_at: "2026-12-26T16:10:00Z", more_count: 2, update_failed: false,
      },
    },
  };
}

async function checkViewport(tab, width, height, textScale = 1) {
  await tab.send("Emulation.setDeviceMetricsOverride", {width, height, deviceScaleFactor: 1, mobile: width <= 430});
  return tab.run(scale => {
    document.documentElement.style.setProperty("--text-scale", String(scale));
    void document.body.offsetHeight;
    const badge = document.querySelector(".ext-row-badge");
    const badgeText = document.querySelector(".ext-row-badge-text");
    const doc = document.documentElement;
    return {
      overflow: doc.scrollWidth - doc.clientWidth,
      badgeFound: Boolean(badge),
      badgeScroll: badgeText?.scrollWidth ?? 0,
      badgeClient: badgeText?.clientWidth ?? 0,
      metaText: document.querySelector(".row .meta")?.textContent ?? "",
    };
  }, textScale);
}

test("long source badge truncates with zero sideways overflow at 320 px, 720 px, 1100 px and 200% text", {skip}, async t => {
  const server = await servePage(pkg, new Map());
  t.after(() => server.close());
  server.state.units = [longBadgeUnit()];

  const tab = await Tab.open(browser, {width: 320, height: 700});
  t.after(() => tab.close());
  await tab.send("Page.navigate", {url: server.origin});
  await tab.until("long source badge row", () => Boolean(document.querySelector(".ext-row-badge-text")));

  const narrow = await checkViewport(tab, 320, 700, 1);
  assert.equal(narrow.badgeFound, true);
  assert.equal(narrow.overflow, 0, `expected 0 px overflow at 320 px, got ${narrow.overflow} px`);
  assert.ok(narrow.badgeScroll > narrow.badgeClient, "long badge actually truncates with ellipsis at 320 px");
  assert.doesNotMatch(narrow.metaText, /source:sentry/);

  for (const [w, h, scale] of [[720, 700, 1], [1100, 740, 1], [320, 700, 2], [1100, 740, 2]]) {
    const res = await checkViewport(tab, w, h, scale);
    assert.equal(res.overflow, 0, `expected 0 px overflow at ${w}x${h} (scale ${scale}), got ${res.overflow} px`);
  }
  assert.deepEqual(tab.problems, [], "no runtime or CSP errors");
});
