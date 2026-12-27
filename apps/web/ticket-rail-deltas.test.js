import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {alignContinuationPath, expandPrerequisiteDeltas, resolveDeltaUpdates} from "./cache.js";
import {applyTicketDeltas} from "./loader.js";
import {ReadRefused} from "./read.js";
import {projectSelector, scopedKey} from "./routes.js";
import {TicketHost, readTicketsPlace, writeTicketsPlace} from "./ticket-intents.js";
import {applyPendingPlace, restoreTicketsPlace, saveTicketsPlace} from "./ticket-views.js";

installDom();
const {RailController, createSeparator, projectSearchThreshold, renderArchivedBanner} = await import("./rail.js");

const project = "proj-demo";
const selector = projectSelector(project);
const makeTicket = (id, over = {}) => ({
  id, project_id: project, key: `CL-${id}`, title: `Ticket ${id}`, revision: "1",
  status_id: "st-q", status_name: "Queued", status_category: "queued", readiness: "ready",
  epic_id: null, triage_id: null, planned_assignee: null, actual_assignee: null,
  tags: [], archived: false, trashed: false, updated_at: "2026-12-26T17:00:00Z", order: "1", ...over,
});

test("prerequisite deltas expand to loaded rows referencing waits_ids or waits_more", () => {
  const tA = makeTicket("A", {status_category: "active", status_name: "Active"});
  const tB = makeTicket("B", {waits_ids: ["A"], waits_more: false});
  const tC = makeTicket("C", {waits_ids: [], waits_more: true});
  const tD = makeTicket("D", {waits_ids: ["X"], waits_more: false});
  const page = {kind: "tickets", data: {tickets_page: {project_id: project, units: [tA, tB, tC, tD].map(ticket => ({kind: "ticket", ticket}))}}};

  const expanded = expandPrerequisiteDeltas(page, project, ["A"]);
  assert.deepEqual(expanded.sort(), ["A", "B", "C"], "includes dependent B and waits_more C, skips unrelated D");

  const state = {projects: [{id: project, selector}], surface: "project", project, expanded: new Set(), filters: {}};
  const resolved = resolveDeltaUpdates(new Map([[selector, new Map([["A", "2"]])]]), page, state);
  assert.equal(resolved.length, 1);
  assert.deepEqual(resolved[0].ids.sort(), ["A", "B", "C"]);

  // Over 50 expanded dependents falls back cleanly to null (full refresh).
  const manyDeps = Array.from({length: 55}, (_, i) => ({kind: "ticket", ticket: makeTicket(`dep-${i}`, {waits_ids: ["A"]})}));
  const bigPage = {kind: "tickets", data: {tickets_page: {project_id: project, units: manyDeps}}};
  assert.equal(expandPrerequisiteDeltas(bigPage, project, ["A"]), null);
});

test("Trash transition forces order_or_group_changed fallback on delta apply", () => {
  const t1 = makeTicket("1", {trashed: false});
  const pageData = {schema_version: 1, tickets_page: {project_id: project, units: [{kind: "ticket", ticket: t1}], counts: {scoped: "1", matched: "1", categories: []}, facets: {statuses: [], tags: [], epics: [], triages: []}, has_more: false, next_cursor: null}};
  const trashedDelta = {...pageData, tickets_page: {...pageData.tickets_page, units: [{kind: "ticket", ticket: {...t1, trashed: true}}]}};
  const res = applyTicketDeltas(pageData, trashedDelta, [scopedKey(project, "1")], {surface: "tickets", archived: false, group: "status", order: "manual"});
  assert.equal(res.applied, true);
  assert.equal(res.removed, 1, "trashed ticket leaves open list");
});

test("createSeparator adjusts width via keyboard (ArrowLeft/ArrowRight/Home/End) within bounds", () => {
  const seen = [];
  const sep = createSeparator({label: "Resize project sidebar", min: 160, max: 360, value: 208, onChange: w => seen.push(w)});
  assert.equal(sep.node.getAttribute("role"), "separator");
  assert.equal(sep.node.getAttribute("aria-valuenow"), "208");
  const fire = (key, shiftKey = false) => sep.node.listeners.get("keydown")[0]({key, shiftKey, preventDefault() {}});
  fire("ArrowRight");
  assert.equal(sep.getWidth(), 224);
  fire("ArrowLeft", true);
  assert.equal(sep.getWidth(), 192);
  fire("Home");
  assert.equal(sep.getWidth(), 160);
  fire("End");
  assert.equal(sep.getWidth(), 360);
  assert.deepEqual(seen, [224, 192, 160, 360]);
});

test("RailController shows project search at >= 12 projects, loads archived projects lazily, and renders archived banner", async () => {
  const railEl = document.getElementById("rail");
  const projectsEl = document.getElementById("projects");
  const shellEl = document.getElementById("shell");
  railEl.append(projectsEl);
  const ctrl = new RailController();
  const asked = [];
  const makeProjects = count => Array.from({length: count}, (_, i) => ({id: `p-${i}`, name: `Project ${i}`, archived: false}));
  const app = {
    state: {surface: "all", project: null, projects: makeProjects(projectSearchThreshold - 1)},
    run: async (_lane, fn) => fn(new AbortController().signal),
    reader: {json: async path => { asked.push(path); return {data: {projects: [{id: "arch-1", name: "Old Game", archived: true}], has_more: false}}; }},
    go: async () => {},
  };
  ctrl.mount(app);
  const searchHost = railEl.querySelectorAll("DIV").find(n => n.classes.has("rail-search-host"));
  assert.equal(searchHost.hidden, true, "hidden below 12 projects");
  assert.equal(asked.length, 0, "archived projects not read while folded");

  app.state.projects = makeProjects(projectSearchThreshold);
  ctrl.sync(app);
  assert.equal(searchHost.hidden, false, "visible from 12 projects on");

  await ctrl.loadArchived(app, null);
  assert.equal(asked.length, 1);
  assert.equal(asked[0], "/v1/projects?state=archived");
  assert.equal(ctrl.archivedProjects[0].id, "arch-1");

  // Older server refusal degrades gracefully once the Archived projects section is opened.
  app.reader.json = async () => { throw new ReadRefused(400, "INVALID_INPUT"); };
  const archHost = railEl.querySelectorAll("DIV").find(n => n.classes.has("rail-archived-host"));
  archHost.querySelectorAll("BUTTON")[0].listeners.get("click")[0]();
  await ctrl.loadArchived(app, null);
  assert.match(archHost.textContent, /Archived projects are available on the desktop/);

  // Hide/show rail sets shell dataset cleanly.
  ctrl.setRailHidden(true, shellEl);
  assert.equal(shellEl.dataset.railHidden, "true");
  ctrl.setRailHidden(false, shellEl);
  assert.equal(shellEl.dataset.railHidden, "false");

  // Archived project banner: plain text in browser, native Restore button on desktop.
  assert.equal(renderArchivedBanner({id: "p1", archived: false}, null), null);
  const browserBanner = renderArchivedBanner({id: "arch-1", archived: true}, null);
  assert.match(browserBanner.textContent, /This project is archived\. You can read everything\./);
  assert.equal(browserBanner.querySelectorAll("BUTTON").length, 0);
  const desktopAsked = [];
  const desktopBanner = renderArchivedBanner({id: "arch-1", archived: true}, {can: k => k === "native_sheet", ask: async (k, p) => { desktopAsked.push([k, p]); }});
  assert.match(desktopBanner.textContent, /Restore project…/);
  desktopBanner.querySelectorAll("BUTTON")[0].listeners.get("click")[0]();
  assert.equal(desktopAsked[0][0], "native_sheet");
});

test("tickets place note aligns with CL-913 unified schema (openTriages, paneWidth, anchors, scrollTop, no search text)", async () => {
  const anchor = `ticket:${scopedKey(project, "t-1")}`;
  const encoded = writeTicketsPlace({
    project, tab: "tickets", openTriages: [{project, id: "tri-1"}, {project, id: "tri-2"}],
    paneWidth: 512, scrollTop: 840, anchors: [{item: anchor, top: 14}], text: "SENSITIVE_SEARCH",
  });
  assert.doesNotMatch(encoded, /SENSITIVE_SEARCH/);
  const parsed = readTicketsPlace(encoded);
  assert.deepEqual(parsed.openTriages, [{id: "tri-1", project}, {id: "tri-2", project}]);
  assert.equal(parsed.paneWidth, 512);
  assert.equal(parsed.project, project);
  assert.equal(parsed.scrollTop, 840);
  assert.deepEqual(parsed.anchors, [{item: anchor, top: 14}]);

  // Round-trip restoreTicketsPlace and saveTicketsPlace through a real TicketHost.
  const sent = [];
  const host = new TicketHost({__checklistHost: {version: 1, capabilities: ["place"], place: encoded, request: async (k, p) => { sent.push([k, p]); return {}; }}});
  const expanded = new Set();
  let widthSet = 0;
  const pane = {
    host, rail: {detailWidth: 512, setDetailWidth: w => { widthSet = w; pane.rail.detailWidth = w; }},
    app: {state: {project, tab: "tickets", expanded}, detail: {view: {kind: "ticket", project, id: "t-1"}}},
    viewport: () => ({scrollTop: 840}),
  };
  restoreTicketsPlace(pane);
  assert.equal(widthSet, 512);
  assert.ok(expanded.has(`triage:${scopedKey(project, "tri-1")}`) && expanded.has(`triage:${scopedKey(project, "tri-2")}`));
  // R2-5: Interim place saves are suppressed while pendingPlaceRestore is waiting for target pages!
  pane.next = "c2";
  pane.orderedTickets = [makeTicket("99")];
  saveTicketsPlace(pane);
  await Promise.resolve();
  assert.equal(sent.length, 0, "pending deep place suppresses premature clamped place saves");
  let anchorRestored = null, scrollRendered = false;
  const box = {scrollTop: 0, scrollHeight: 400, clientHeight: 400};
  pane.heights = {restoreAnchor: (_l, a) => { anchorRestored = a; return 0; }};
  pane.render = m => { if (m === "scroll") scrollRendered = true; };
  applyPendingPlace(pane, document.getElementById("list"), box);
  assert.ok(pane.pendingPlaceRestore, "retains pending deep place while target ticket is not yet loaded");
  assert.equal(box.scrollTop, 0);
  // Once page N loads the target anchor and height, applyPendingPlace restores it and re-enables place saving.
  pane.next = null;
  pane.orderedTickets = [makeTicket("t-1")];
  box.scrollHeight = 5000;
  const targetLi = document.createElement("li");
  targetLi.dataset.ticketKey = scopedKey(project, "t-1");
  const listEl = document.getElementById("list");
  const origQuery = listEl.querySelector.bind(listEl);
  listEl.querySelector = sel => (sel.includes("t-1") ? targetLi : origQuery(sel));
  try { applyPendingPlace(pane, listEl, box); } finally { listEl.querySelector = origQuery; }
  await Promise.resolve();
  assert.equal(pane.pendingPlaceRestore, null);
  assert.equal(box.scrollTop, 840);
  assert.equal(scrollRendered, true);
  assert.deepEqual(anchorRestored, {key: scopedKey(project, "t-1"), top: 14});
  saveTicketsPlace(pane);
  await Promise.resolve();
  assert.equal(sent.length, 1);
  assert.equal(sent[0][0], "place");
  const saved = readTicketsPlace(sent[0][1].place);
  assert.equal(saved.paneWidth, 512);
  assert.deepEqual(saved.openTriages, [{id: "tri-1", project}, {id: "tri-2", project}]);
  assert.deepEqual(saved.open, {id: "t-1", kind: "ticket", project});
});

test("F10: rail search filters both active and archived projects and opening archived never duplicates into active list", async () => {
  const railEl = document.getElementById("rail"), projectsEl = document.getElementById("projects");
  railEl.replaceChildren(projectsEl);
  const active12 = Array.from({length: 12}, (_, i) => ({id: `p-${i}`, name: `Other ${i}`, archived: false}));
  const paintActive = list => {
    projectsEl.replaceChildren(...list.map(p => {
      const li = document.createElement("li"), btn = document.createElement("button");
      btn.textContent = p.name; btn.dataset.key = `project:${p.id}`; li.append(btn); return li;
    }));
  };
  paintActive(active12);
  const ctrl = new RailController();
  const app = {
    state: {surface: "all", project: null, projects: [...active12]},
    run: async (_lane, fn) => fn(new AbortController().signal),
    reader: {json: async () => ({data: {projects: [{id: "arch-1", name: "Old work", archived: true}], has_more: false}})},
    go: async () => { paintActive(app.state.projects); ctrl.sync(app); },
  };
  ctrl.mount(app);
  const archBtn = railEl.querySelectorAll("BUTTON").find(b => b.dataset.key === "rail:archived-toggle");
  archBtn.listeners.get("click")[0]();
  await ctrl.loadArchived(app, null);
  // Searching "Other 10" hides "Old work" inside archived projects list; folding & reopening while filtered then clearing keeps "Old work" visible!
  const search = railEl.querySelectorAll("INPUT").find(i => i.dataset.key === "rail:search");
  search.value = "Other 10";
  search.listeners.get("input")[0]({currentTarget: search});
  const archHost = railEl.querySelectorAll("DIV").find(n => n.classes.has("rail-archived-host"));
  assert.equal(archHost.querySelectorAll("LI")[0].hidden, true, "archived project hidden when search does not match");
  archBtn.listeners.get("click")[0]();
  archBtn.listeners.get("click")[0]();
  search.value = "";
  search.listeners.get("input")[0]({currentTarget: search});
  assert.equal(archHost.querySelectorAll("LI")[0].hidden, false, "archived project reappears after fold/reopen and clear");
  const openArch = railEl.querySelectorAll("BUTTON").find(b => b.dataset.key === "archived-project:arch-1");
  openArch.listeners.get("click")[0]();
  assert.equal(projectsEl.querySelectorAll("LI").length, 12, "archived project never duplicated in active #projects");
});

test("alignContinuationPath preserves cursor-issuing page facets query for DesktopProjection cursor binding", () => {
  const build = c => `/v1/projects/${selector}/tickets?limit=50${c ? `&cursor=${c}` : ""}&filter=abc&facets=none`;
  const alignedFromNoFacets = alignContinuationPath(build, `/v1/projects/${selector}/tickets?limit=50&filter=abc`);
  assert.equal(alignedFromNoFacets("c-2"), `/v1/projects/${selector}/tickets?limit=50&cursor=c-2&filter=abc`);
  assert.equal(alignedFromNoFacets(null), `/v1/projects/${selector}/tickets?limit=50&filter=abc&facets=none`);
  const alignedFromFacetsNone = alignContinuationPath(build, `/v1/projects/${selector}/tickets?limit=50&filter=abc&facets=none`);
  assert.equal(alignedFromFacetsNone("c-2"), `/v1/projects/${selector}/tickets?limit=50&cursor=c-2&filter=abc&facets=none`);
});
