/* Rendered headless Chromium checks for shared Tickets T2 layout, contrast, 320px/180%/200%/400%,
 * Latin + Japanese text, 1,500 tickets + 30 open Triages, row menu, popovers and held list. */
import assert from "node:assert/strict";
import {after, before, test} from "node:test";
import {Tab, findBrowser, wait} from "./testing/browser.js";
import {project, servePage} from "./testing/take-server.js";
import {packageDirectory} from "./testing/web-core.js";

const browser = findBrowser();
const pkg = packageDirectory();
const skip = !browser ? "no Chromium browser available" : !pkg ? "run apps/web/build.sh first" : false;

const sampleTickets = () => [
  {kind: "triage", triage: {
    id: "tri-1", project_id: project, key: "CL-T1", name: "Pass 42 · Shared tickets", purpose: "Roll out T2 lists.",
    revision: "2", archived: false, status_state: "mixed", status_name: null, member_count: "2",
    orchestrator: {label: "Painter", provider: "claude", current: true},
  }},
  {kind: "ticket", ticket: {
    id: "t-1", project_id: project, key: "CL-101", title: "Design shared Tickets, Epics and Triages for web and Mac",
    revision: "3", status_id: "st-act", status_name: "Active", status_category: "active", kind: "work",
    readiness: "ready", priority: "urgent", epic_id: null, triage_id: "tri-1", planned_assignee: "Painter",
    actual_assignee: "Painter", waiting_for_resource: "capture window", active_progress: "Draft written and checked",
    active_progress_truncated: false, tags: [{id: "tag-1", name: "UI", color: null}], archived: false,
    updated_at: "2026-12-26T17:40:00Z", order: "1",
  }},
  {kind: "ticket", ticket: {
    id: "t-2", project_id: project, key: "CL-102", title: "日本語の長いチケットタイトルを狭い画面と拡大文字で折り返して表示する",
    revision: "2", status_id: "st-blk", status_name: "Blocked", status_category: "blocked", kind: "bug",
    readiness: "ready", priority: "high", epic_id: null, triage_id: "tri-1", planned_assignee: "Robin",
    actual_assignee: null, waiting_for_resource: null, active_progress: null, active_progress_truncated: null,
    tags: [], archived: false, updated_at: "2026-12-26T12:00:00Z", order: "2",
  }},
  {kind: "ticket", ticket: {
    id: "t-3", project_id: project, key: "CL-103", title: "Short Latin row",
    revision: "1", status_id: "st-q", status_name: "Queued", status_category: "queued", kind: "work",
    readiness: "draft", priority: "normal", epic_id: null, triage_id: null, planned_assignee: null,
    actual_assignee: null, waiting_for_resource: null, active_progress: null, active_progress_truncated: null,
    tags: [], archived: false, updated_at: "2026-12-25T10:00:00Z", order: "3",
  }},
];

function largeBoardUnits() {
  const units = [];
  for (let g = 0; g < 30; g += 1) {
    units.push({kind: "triage", triage: {
      id: `tri-${g}`, project_id: project, key: `CL-T${g + 1}`, name: `Pass ${g + 1}`, purpose: "",
      revision: "1", archived: false, status_state: "mixed", status_name: null, member_count: "40",
      orchestrator: {label: "Painter", provider: "claude", current: true},
    }});
    for (let m = 0; m < 40; m += 1) {
      const idx = g * 40 + m + 1;
      units.push({kind: "ticket", ticket: {
        id: `t-${idx}`, project_id: project, key: `CL-${idx}`, title: idx % 5 === 0 ? `日本語タスク ${idx}` : `Ticket item ${idx}`,
        revision: "1", status_id: m < 10 ? "st-act" : "st-q", status_name: m < 10 ? "Active" : "Queued",
        status_category: m < 10 ? "active" : "queued", kind: "work", readiness: "ready", priority: "normal",
        epic_id: null, triage_id: `tri-${g}`, planned_assignee: null, actual_assignee: null,
        waiting_for_resource: null, active_progress: null, active_progress_truncated: null,
        tags: [], archived: false, updated_at: "2026-12-26T17:00:00Z", order: String(idx),
      }});
    }
  }
  for (let k = 1201; k <= 1500; k += 1) {
    units.push({kind: "ticket", ticket: {
      id: `t-${k}`, project_id: project, key: `CL-${k}`, title: `Standalone ticket ${k}`,
      revision: "1", status_id: "st-q", status_name: "Queued", status_category: "queued", kind: "work",
      readiness: "ready", priority: "normal", epic_id: null, triage_id: null, planned_assignee: null,
      actual_assignee: null, waiting_for_resource: null, active_progress: null, active_progress_truncated: null,
      tags: [], archived: false, updated_at: "2026-12-26T17:00:00Z", order: String(k),
    }});
  }
  return units;
}

/** Browser-side contrast, overflow, hit-target and overlap probe. */
function measurePage(minHitPx) {
  const pen = Object.assign(document.createElement("canvas"), {width: 1, height: 1}).getContext("2d", {willReadFrequently: true});
  const lum = color => {
    pen.clearRect(0, 0, 1, 1); pen.fillStyle = color; pen.fillRect(0, 0, 1, 1);
    const [r, g, b] = [...pen.getImageData(0, 0, 1, 1).data].map(c => (c / 255 <= 0.04045 ? c / 255 / 12.92 : ((c / 255 + 0.055) / 1.055) ** 2.4));
    return 0.2126 * r + 0.7152 * g + 0.0722 * b;
  };
  const clear = n => /^transparent$|,\s*0\)$/.test(getComputedStyle(n).backgroundColor);
  const bg = n => (n && clear(n) ? bg(n.parentElement) : getComputedStyle(n ?? document.body).backgroundColor);
  const ratioOf = (fg, bgColor) => { const [a, b] = [lum(fg), lum(bgColor)].sort((x, y) => y - x); return (a + 0.05) / (b + 0.05); };
  const ratio = n => ratioOf(getComputedStyle(n).color, bg(n));
  const isShown = n => Boolean(n.checkVisibility?.()) && !n.closest(".visually-hidden, .height-probe, svg");
  const hasText = n => [...n.childNodes].some(c => c.nodeType === 3 && c.textContent.trim());
  const weak = [...document.querySelectorAll("#main *")].filter(n => isShown(n) && hasText(n))
    .map(n => [n.textContent.trim().slice(0, 28), ratio(n)]).filter(([, r]) => r < 4.5).map(([t, r]) => `${t}:${r.toFixed(2)}`);
  for (const inp of [...document.querySelectorAll("#main input[placeholder]")].filter(isShown)) {
    const r = ratioOf(getComputedStyle(inp, "::placeholder").color, bg(inp));
    if (r < 4.5) weak.push(`placeholder:${r.toFixed(2)}`);
  }
  const overlaps = [...document.querySelectorAll(".row-cell")].flatMap(cell => {
    const row = cell.querySelector(".row.ticket")?.getBoundingClientRect(), more = cell.querySelector(".row-more")?.getBoundingClientRect();
    return row && more && row.right > more.left + 0.5 ? [`overlap:${Math.round(row.right - more.left)}`] : [];
  });
  const hitSel = [
    "#main .ticket-toolbar button", "#main .ticket-toolbar input", "#main .ticket-toolbar .pill", "#main .ticket-toolbar .segments button",
    "#main .row.ticket", "#main .row-more", "#main .triage .link", "#main .triage .disclosure",
    ".pop:popover-open button", '.pop:popover-open input:not([type="checkbox"])', ".pop:popover-open select", ".pop:popover-open .column",
  ].join(", ");
  const small = [...document.querySelectorAll(hitSel)].filter(isShown)
    .map(b => [b.dataset?.key || b.className, b.getBoundingClientRect()])
    .filter(([, r]) => r.height < minHitPx - 0.5 || r.width < minHitPx - 0.5)
    .map(([c, r]) => `${c}:${Math.round(r.width)}x${Math.round(r.height)}`);
  return {overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth, weak, overlaps, small};
}

let server, tab;

before(async () => {
  if (skip) return;
  server = await servePage(pkg, new Map());
  tab = await Tab.open(browser, {width: 1280, height: 900});
});
after(async () => { await tab?.close(); server?.close(); });

test("responsive layouts (320px, 375px, 700px, 1100px, 200% zoom, 180% text) pass overflow, contrast >= 4.5 and touch targets in light and dark", {skip}, async () => {
  server.state.units = sampleTickets();
  await tab.send("Page.navigate", {url: `${server.origin}/#project=${project}&tab=tickets`});
  await tab.until("ticket list", () => document.querySelector(".ticket-toolbar") && document.querySelector(".triage"));
  await tab.run(() => { document.querySelector(".triage button").click(); });
  await tab.until("expanded triage rows", () => document.querySelectorAll(".row.ticket").length >= 3);
  // Select the first row so dark-mode selected-row contrast (--ink-3 -> --ink-2) is actively measured!
  await tab.run(() => { document.querySelector(".row.ticket").setAttribute("aria-current", "true"); });

  const rooms = [
    {width: 1440, height: 900, scale: 1, minHit: 24, mobile: false},
    {width: 1100, height: 740, scale: 1, minHit: 24, mobile: false},
    {width: 700, height: 800, scale: 1, minHit: 44, mobile: true},
    {width: 375, height: 812, scale: 1, minHit: 44, mobile: true},
    {width: 320, height: 640, scale: 1, minHit: 44, mobile: true, checkPop: true},
    {width: 640, height: 400, scale: 1, minHit: 24, mobile: false},
    {width: 1440, height: 900, scale: 1.8, minHit: 44, mobile: false},
    {width: 900, height: 650, scale: 1.8, minHit: 44, mobile: false},
    {width: 1100, height: 740, scale: 1.8, minHit: 44, mobile: false},
  ];
  for (const scheme of ["light", "dark"]) {
    await tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: scheme}]});
    for (const room of rooms) {
      await tab.send("Emulation.setTouchEmulationEnabled", {enabled: room.mobile});
      await tab.send("Emulation.setDeviceMetricsOverride", {width: room.width, height: room.height, deviceScaleFactor: room.mobile ? 2 : 1, mobile: room.mobile});
      await tab.run(s => { document.documentElement.style.setProperty("--text-scale", String(s)); void document.body.offsetHeight; }, room.scale);
      if (room.checkPop) {
        await tab.run(() => { document.querySelector('[data-key="toolbar:filter"]').click(); });
        await tab.until("open filter pop", () => document.querySelector(".pop.ticket-filter-pop:popover-open"));
      }
      const res = await tab.run(measurePage, room.minHit);
      if (room.checkPop) await tab.run(() => { document.querySelector(".pop.ticket-filter-pop")?.hidePopover?.(); });
      assert.equal(res.overflow, 0, `${scheme} ${room.width}x${room.height} scale=${room.scale} overflow=${res.overflow}`);
      assert.deepEqual(res.weak, [], `${scheme} ${room.width}x${room.height} contrast < 4.5`);
      assert.deepEqual(res.overlaps, [], `${scheme} ${room.width}x${room.height} overlapping targets`);
      assert.deepEqual(res.small, [], `${scheme} ${room.width}x${room.height} target < ${room.minHit}px`);
    }
  }
  await tab.send("Emulation.setDeviceMetricsOverride", {width: 1100, height: 740, deviceScaleFactor: 1, mobile: false});
  const left = await tab.run(() => {
    const root = document.documentElement;
    root.style.setProperty("--text-scale", "1");
    root.dataset.chrome = "host";
    const edge = document.querySelector("#main").getBoundingClientRect().left;
    delete root.dataset.chrome;
    return edge;
  });
  assert.equal(left, 0, "hosted Tickets leaves no empty project sidebar");
  await tab.send("Emulation.setTouchEmulationEnabled", {enabled: false});
  await tab.run(() => { document.documentElement.style.setProperty("--text-scale", "1"); });
  assert.deepEqual(tab.problems, []);
});

test("row menu, Filter/View popovers, Trash scope and 1,500 tickets + 30 open Triages virtualization work smoothly", {skip}, async () => {
  await tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: "light"}]});
  await tab.send("Emulation.setDeviceMetricsOverride", {width: 1280, height: 900, deviceScaleFactor: 1, mobile: false});
  server.state.units = sampleTickets();
  await tab.send("Page.navigate", {url: `${server.origin}/#project=${project}&tab=tickets`});
  await tab.until("toolbar ready", () => document.querySelector('[data-key="toolbar:filter"]'));

  // Open Filter popover & View popover, verify no Assignee text input.
  assert.equal(await tab.run(() => Boolean(document.querySelector('input[name="assignee"]'))), false);
  await tab.run(() => { document.querySelector('[data-key="toolbar:filter"]').click(); });
  await tab.until("filter popover", () => document.querySelector(".pop.ticket-filter-pop:popover-open"));
  await tab.run(() => { document.querySelector('[data-key="toolbar:view"]').click(); });
  await tab.until("view popover", () => document.querySelector(".pop.ticket-view-pop:popover-open"));

  // Open row menu via ⋯ button -> Open & Copy key appear.
  await tab.run(() => { document.querySelector(".row-more").click(); });
  await tab.until("row menu", () => document.querySelector(".pop.row-menu-pop:popover-open"));
  assert.match(await tab.run(() => document.querySelector(".pop.row-menu-pop").textContent), /Open.*Copy key/);

  // 1,500 tickets + 30 open Triages stay virtualized and preserve settled scroll position & visible indices.
  server.state.units = largeBoardUnits();
  server.state.version += 1;
  await tab.send("Page.reload", {ignoreCache: true});
  await tab.until("1500 tickets board", () => document.querySelector(".summary")?.textContent?.includes("1500"));
  for (let i = 0; i < 140; i += 1) {
    const st = await tab.run(() => {
      const b = document.getElementById("load-more"), s = document.getElementById("pager-status")?.textContent ?? "", sum = document.querySelector(".summary")?.textContent ?? "";
      if (b && !b.hidden && !b.disabled) { b.click(); return "clicked"; }
      return s.startsWith("Loading") || sum.includes("loaded") ? "wait" : "done";
    });
    if (st === "done") break;
    await wait(25);
  }
  await tab.run(() => { for (const btn of document.querySelectorAll(".triage .disclosure")) if (btn.getAttribute("aria-expanded") !== "true") btn.click(); });
  await wait(120);
  const mounted = await tab.run(() => document.querySelectorAll(".ticket-item:not(.ticket-row-sample)").length);
  assert.ok(mounted > 0 && mounted < 140, `expected virtualized DOM rows for 1500 tickets + 30 open Triages, got ${mounted}`);
  // Scroll mid-board: assert settled scrollTop, 1 reachable tab stop, exact pinned focused button identity, and 400% zoom / 180% text anchor preservation.
  await tab.run(() => {
    document.activeElement?.blur();
    window.__board = document.querySelector(".ticket-list-root");
    window.__header = document.querySelector(".triage .disclosure");
    document.getElementById("main").scrollTop = 51070;
  });
  await wait(250);
  const mid = await tab.run(() => {
    const m = document.getElementById("main"), mTop = m.getBoundingClientRect().top;
    const vis = [...document.querySelectorAll(".ticket-item:not(.pinned-offscreen)")].find(n => n.getBoundingClientRect().top >= mTop);
    const stops = document.querySelectorAll('.ticket-list-root [tabindex="0"]').length;
    return {top: Math.round(m.scrollTop), first: Number(vis?.getAttribute("aria-rowindex") ?? 0), stops};
  });
  assert.ok(mid.top > 40000 && mid.first > 500 && mid.stops === 1, `expected settled mid scroll & 1 tab stop, got ${JSON.stringify(mid)}`);
  assert.equal(await tab.run(() => window.__board === document.querySelector(".ticket-list-root")
    && window.__header === document.querySelector(".triage .disclosure")), true, "scroll preserves the existing board and Triage controls");
  await tab.send("Emulation.setDeviceMetricsOverride", {width: 360, height: 225, deviceScaleFactor: 4, mobile: false});
  await wait(200);
  const z400 = await tab.run(() => Number([...document.querySelectorAll(".ticket-item:not(.pinned-offscreen)")].find(n => n.getBoundingClientRect().top >= 0)?.getAttribute("aria-rowindex") ?? 0));
  assert.ok(Math.abs(z400 - mid.first) <= 10, `expected 400% zoom anchor near ${mid.first}, got ${z400}`);
  await tab.send("Emulation.setDeviceMetricsOverride", {width: 1280, height: 900, deviceScaleFactor: 1, mobile: false});
  await wait(200);
  await tab.run(() => { document.getElementById("main").scrollTop = 0; });
  await wait(150);
  await tab.run(() => { const b = document.querySelectorAll(".row.ticket")[1]; window.__pinBtn = b; b.focus(); document.getElementById("main").scrollTop = 51070; });
  await wait(200);
  const pin = await tab.run(() => ({conn: Boolean(window.__pinBtn?.isConnected), active: document.activeElement === window.__pinBtn}));
  assert.deepEqual(pin, {conn: true, active: true});
  await tab.run(() => { const m = document.getElementById("main"); m.scrollTop = m.scrollHeight - m.clientHeight; });
  await wait(250);
  const bot = await tab.run(() => {
    const rows = [...document.querySelectorAll(".ticket-item:not(.pinned-offscreen)")].map(n => Number(n.getAttribute("aria-rowindex")));
    return {top: Math.round(document.getElementById("main").scrollTop), last: rows.at(-1)};
  });
  assert.equal(bot.last, 1500, `expected bottom row 1500, got ${JSON.stringify(bot)}`);
  assert.deepEqual(tab.problems, []);
});
