import assert from "node:assert/strict";
import {test} from "node:test";
import {ticketApp, projects, project, skip} from "./testing/ticket-app.js";
const {ui} = await import("./layout.js");
const {scopedKey} = await import("./routes.js");
const {TicketHost, writeTicketsPlace} = await import("./ticket-intents.js");
const {offerHostCommands} = await import("./ticket-select.js");
const {buildViewPopoverArgs} = await import("./ticket-views.js");
const {applyTicketProjects, decodeTicketWindow, openedRecords, selectTicketWindow} = await import("./ticket-window.js");

const ticket = {kind: "ticket", project, id: "task-1"};
const epic = {kind: "epic", project, id: "epic-1"};
const triage = {kind: "triage", project, id: "triage-1"};
const batch = {kind: "batch", project, id: "batch-1"};
const snapshot = (open, tab = "tickets", query = {}) => ({tab, project, query: JSON.stringify({project, ...query}),
  open: JSON.stringify(open), openTriages: "[]"});
const button = (node, key) => node.querySelector('[data-key="' + key + '"]');
function press(node, key) {
  const found = button(node, key);
  assert.ok(found, key);
  found.listeners.get("click")[0]({currentTarget: found, stopPropagation() {}});
}

function setup(t, initial) {
  const place = writeTicketsPlace({project, tab: "tickets", open: triage, openTriages: [triage]});
  return ticketApp(t, {place,
    capabilities: ["place", "view", "saved_view", "ticket_selection", "deselect", "group_form", "bulk_form", "native_sheet", "new_ticket"],
    reply(kind, payload) {
      if (kind === "view" && !payload.query) return initial;
      if (kind === "saved_view") return snapshot([], "tickets", {search: payload.form});
    },
  });
}

test("native window rejects stale projects, restores scoped facets and excludes unknown parents", () => {
  const query = {surface: "done", grouping: "epic", order: "updated_desc", tag_ids: ["blue"], tag_mode: "all", epic: "none"};
  const saved = snapshot([epic, {...ticket, project: "elsewhere"}, ticket], "tickets", query);
  const restored = decodeTicketWindow(JSON.stringify(saved), projects);
  assert.deepEqual(restored.open, [epic, ticket]);
  assert.deepEqual(restored.filters.tag_ids, [scopedKey(project, "blue")]);
  assert.equal(restored.filters.epic_id, "none");
  assert.equal(restored.filters.status, "done");
  assert.equal(restored.filters.order, "updated_desc");
  assert.equal(restored.filters.archived, true);
  assert.equal(decodeTicketWindow(saved, []), null);
  assert.equal(decodeTicketWindow({...saved, query: '{"project":"elsewhere"}'}, projects), null);
});

test("desktop restores the originating Epic tab, nested ticket and Back without duplicate reads", {skip}, async t => {
  const {app, calls, reads} = setup(t, snapshot([epic, ticket], "epics", {search: "private words", surface: "closed"}));
  assert.equal(await app.main.load("initial"), true);
  assert.equal(reads.some(path => path.includes("task-1")), false);
  assert.ok(reads.some(path => path.includes("archived=true") && new URL(path, "https://example.test").searchParams.get("text") === "private words"));
  assert.equal(app.main.page.kind, "epics");
  await app.detail.load("passive");
  assert.equal(reads.filter(path => path.endsWith("/task-1")).length, 1);
  assert.deepEqual(openedRecords(app.detail), [epic, ticket]);
  assert.ok(button(ui.list, "epics:search"));
  offerHostCommands(app.main);
  await window.__checklistPage.back();
  assert.match(ui.detailBody.textContent, /9 of 14/);
  assert.deepEqual(openedRecords(app.detail), [epic]);
  assert.ok(calls.some(call => call.kind === "deselect"));
  assert.deepEqual(JSON.parse(calls.findLast(call => call.kind === "view").payload.open), [epic]);
  window.__checklistPage.close();
  assert.deepEqual(JSON.parse(calls.findLast(call => call.kind === "view").payload.open), []);
  assert.equal(calls.filter(call => call.kind === "place").some(call => JSON.stringify(call).includes("private words")), false);
});

test("Ticket startup honors empty open groups, reports typing immediately and exposes project-only forms", {skip}, async t => {
  const {app, calls} = setup(t, snapshot([]));
  assert.equal(await app.main.load("initial"), true);
  assert.equal(app.state.expanded.size, 0);
  assert.equal(app.detail.view, null);
  const search = button(ui.toolbar, "filter:text");
  search.listeners.get("input")[0]({currentTarget: {value: "unsaved words"}});
  assert.equal(JSON.parse(calls.at(-1).payload.query).search, "unsaved words");
  clearTimeout(app.main.filterPop.debounce.timer);
  press(ui.toolbar, "toolbar:new-triage");
  assert.deepEqual(calls.at(-1), {kind: "group_form", payload: {group: "triage", form: "new", project_id: project}});
  press(ui.toolbar, "toolbar:select");
  for (const change of ["undo", "recover"]) {
    press(ui.toolbar, "bulk:" + change);
    assert.deepEqual(calls.at(-1), {kind: "bulk_form", payload: {project_id: project, change}});
  }
});

test("native selection and saved views restore the host response even if the old place has a Triage", {skip}, async t => {
  const {app} = setup(t, snapshot([]));
  await app.main.load("initial");
  offerHostCommands(app.main);
  await window.__checklistPage.select(JSON.stringify({...snapshot([triage, batch]), openTriages: JSON.stringify([triage])}));
  assert.equal(app.state.expanded.has("triage:" + scopedKey(project, triage.id)), true);
  assert.match(ui.detailBody.textContent, /Round 1/);
  await app.detail.back();
  assert.ok(button(ui.detailBody, "segment:triage:batches"));
  assert.ok(app.detail.paths().some(path => path.includes("triage_id=triage-1")));
  const args = buildViewPopoverArgs(app.main, project, () => {});
  await args.onApply({id: "saved-view"});
  assert.equal(app.state.filters.text, "apply");
  assert.equal(app.detail.view, null);
  assert.equal(app.state.expanded.size, 0);
  await args.onUseDefaults();
  assert.equal(app.state.filters.text, "defaults");
});

test("a late selection cannot restore a ticket after a later close", async () => {
  const slow = Promise.withResolvers();
  const app = {state: {projects, project, tab: "tickets"}, go: () => slow.promise, detail: {show: assert.fail}};
  const pane = app.main = {app, host: new TicketHost({}), render() {}};
  const first = selectTicketWindow(pane, snapshot([ticket]));
  app.go = async () => {};
  app.state.expanded = new Set();
  await selectTicketWindow(pane, snapshot([]));
  slow.resolve();
  await first;
  assert.equal(pane.windowTurn, null);
});

test("desktop Move and detail chevrons open the adjacent visible ticket with its project scope", {skip}, async t => {
  const {app} = setup(t, snapshot([ticket]));
  await app.main.load("initial");
  const first = {project_id: project, id: ticket.id}, other = {project_id: "other", id: ticket.id};
  app.main.orderedTickets = [first, other];
  ui.list.replaceChildren(...app.main.orderedTickets.map(row => {
    const button = document.createElement("button");
    button.dataset.key = "ticket:" + scopedKey(row.project_id, row.id);
    return button;
  }));
  app.main.activeRowKey = "ticket:" + scopedKey("other", ticket.id);
  await app.detail.load("passive");
  const selected = [];
  app.select = (row, trigger) => {
    selected.push(row);
    app.state.selected = trigger.dataset.key;
  };
  offerHostCommands(app.main);
  await window.__checklistPage.move(1);
  assert.deepEqual(selected, [other]);
  press(ui.detailBody, "detail:prev");
  assert.deepEqual(selected, [other, first]);
  await window.__checklistPage.move(-1);
  assert.equal(selected.length, 2);
});

test("desktop Move follows the expanded Triage and then ordinary tickets in both directions", {skip}, async t => {
  const {app} = setup(t, snapshot([ticket]));
  await app.main.load("initial");
  const page = app.main.page.data.tickets_page;
  const member = page.units.find(unit => unit.kind === "ticket").ticket;
  const ordinary = {...member, id: "outside", key: "CL-99", triage_id: null};
  app.main.page.data.tickets_page = {...page, units: [{kind: "ticket", ticket: ordinary}, ...page.units]};
  app.state.expanded.add("triage:" + scopedKey(project, triage.id));
  app.main.render("toolbar");
  assert.deepEqual(app.main.orderedTickets.map(row => row.id), [ticket.id, ordinary.id]);
  const opened = [];
  app.select = (row, trigger) => {
    opened.push(row.id);
    app.state.selected = trigger.dataset.key;
  };
  offerHostCommands(app.main);
  await window.__checklistPage.move(1);
  await window.__checklistPage.move(-1);
  assert.deepEqual(opened, [ordinary.id, ticket.id]);
});

test("desktop Back keeps the Triage parent while Close dismisses the stack", {skip}, async t => {
  const {app} = setup(t, snapshot([triage, ticket]));
  await app.main.load("initial");
  await app.detail.load("passive");
  offerHostCommands(app.main);
  assert.deepEqual(openedRecords(app.detail), [triage, ticket]);
  await window.__checklistPage.back();
  assert.deepEqual(openedRecords(app.detail), [triage]);
  window.__checklistPage.close();
  assert.deepEqual(openedRecords(app.detail), []);
});

test("the Mac project catalog applies archive and restore to an open ticket with the same ID and name", {skip}, async t => {
  const {app, calls} = setup(t, snapshot([ticket]));
  function catalog(archived, first = false) {
    const data = {projects: projects.map(row => ({...row, archived, revision: "1"}))};
    const raw = first ? {data, events_covered: true, event_cursor: "view_1"} : {data};
    return JSON.parse(app.core[first ? "decodeBootstrap" : "decodeProjects"](JSON.stringify(raw))).projects;
  }
  app.state.projects = catalog(true, true);
  await app.main.load("initial");
  await app.detail.load("passive");
  for (const archived of [true, false, true]) {
    await applyTicketProjects(app, catalog(archived));
    assert.equal(app.detail.readOnly, archived);
    for (const key of ["toolbar:new-ticket", "toolbar:new-triage", "toolbar:select"]) {
      assert.equal(Boolean(button(ui.toolbar, key)), !archived, key);
    }
    assert.equal(Boolean(button(ui.toolbar, "archived:restore")), archived);
    if (archived) {
      press(ui.toolbar, "archived:restore");
      assert.deepEqual(calls.at(-1), {kind: "native_sheet", payload: {project_id: project, sheet: "project_settings"}});
    } else {
      assert.ok(calls.some(call => call.kind === "ticket_selection"));
      app.main.selection.enter();
    }
  }
  assert.equal(app.main.selection.active, false);
  assert.deepEqual(openedRecords(app.detail), [ticket]);
});
