import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {loadWebCore} from "./testing/web-core.js";
import {arrange, visibleOrder} from "./ticket-groups.js";
import {ticketSections, triageDisclosureKey} from "./tickets-view.js";

installDom();
const {core, skip} = await loadWebCore();
const project = "proj-qual";
const triage = {id: "pass", project_id: project, key: "QL-T1", name: "Pass", member_count: "8"};

function closed(n, category, archived = false) {
  return {kind: "ticket", ticket: {
    id: `t-${n}`, project_id: project, key: `QL-${n}`, title: `Ticket ${n}`, revision: "1",
    status_id: category, status_category: category, status_name: category === "done" ? "Done" : "Canceled",
    kind: "work", readiness: "ready", priority: "normal", epic_id: null, triage_id: null,
    planned_assignee: null, actual_assignee: null, tags: [], archived, trashed: false,
    updated_at: null, order: String(n),
  }};
}

const done = n => closed(n, "done");
const canceled = n => closed(n, "canceled");
const mixed = [
  closed(1, "canceled", true), done(2), closed(3, "done", true), canceled(4),
  done(5), closed(6, "canceled", true), canceled(7), closed(8, "done", true),
];
const expected = ["QL-2", "QL-5", "QL-4", "QL-7", "QL-3", "QL-8", "QL-1", "QL-6"];

function page(units) {
  const count = String(units.length);
  return {schema_version: 1, tickets_page: {
    project_id: project, units, facets: {statuses: [], tags: [], epics: [], triages: []},
    counts: {scoped: count, matched: count, categories: []}, has_more: false, next_cursor: null,
  }};
}

function displayed(data, expanded = new Set()) {
  const ctx = {group: "status", shared: true, expanded, onToggle() {}, onSelect() {}};
  const [grid] = ticketSections(data, ctx);
  const names = grid.querySelectorAll(".ticket").map(btn => btn.getAttribute("aria-label"));
  const keys = names.map(name => name.split(",")[0]);
  const ordered = visibleOrder(arrange(data.tickets_page, ctx.group), expanded);
  assert.deepEqual(keys, ordered.map(t => t.key), "display and keyboard order agree");
  return {keys, names, grid};
}

test("Closed All preserves the service order of Done, Canceled and archived Done", {skip}, () => {
  const data = page([done(9), canceled(10), closed(11, "done", true)]);
  const decoded = JSON.parse(core.decodeRichTickets(JSON.stringify({data}), JSON.stringify({project_id: project})));
  const {keys, names, grid} = displayed(decoded);
  assert.deepEqual(keys, ["QL-9", "QL-10", "QL-11"]);
  assert.deepEqual(grid.querySelectorAll("h2").map(node => node.textContent),
    ["Done · 1", "Canceled · 1", "Archived · Done · 1"]);
  assert.match(names[2], /Done, archived/);
});

test("mixed Closed lists keep manual order within each state and put archived groups last", () => {
  const data = page(mixed);
  const {keys, names, grid} = displayed(data);
  assert.deepEqual(keys, expected);
  assert.deepEqual(grid.querySelectorAll("h2").map(node => node.textContent),
    ["Done · 2", "Canceled · 2", "Archived · Done · 2", "Archived · Canceled · 2"]);
  assert.match(names[6], /Canceled, archived/);
  for (const group of ["none", "epic"]) {
    assert.deepEqual(visibleOrder(arrange(data.tickets_page, group)).map(t => t.key), mixed.map(u => u.ticket.key));
  }
});

test("an expanded Triage uses the same archive ordering independently of ordinary rows", () => {
  const members = mixed.map(({ticket}) => ({kind: "ticket", ticket: {...ticket, triage_id: triage.id}}));
  const data = page([{kind: "triage", triage}, ...members, done(9), canceled(10), closed(11, "done", true)]);
  const {keys, grid} = displayed(data, new Set([triageDisclosureKey(triage)]));
  assert.deepEqual(keys, [...expected, "QL-9", "QL-10", "QL-11"]);
  assert.deepEqual(grid.querySelectorAll("h4").map(node => node.textContent),
    ["Done · 2", "Canceled · 2", "Archived · Done · 2", "Archived · Canceled · 2"]);
});

test("Trash keeps its existing status sections when a ticket was previously archived", () => {
  const rows = mixed.map(({ticket}) => ({kind: "ticket", ticket: {...ticket, trashed: true}}));
  assert.deepEqual(arrange(page(rows).tickets_page, "status").sections.map(s => s.key), ["done", "canceled"]);
});

const {App} = await import("./app.js");
const {ui} = await import("./layout.js");
const {projectSelector} = await import("./routes.js");
const {classifyHeldUpdate} = await import("./row-heights.js");
const joined = ["Done · 1", "Canceled · 2"];
const split = ["Done · 1", "Canceled · 1", "Archived · Canceled · 1"];
const lastRow = () => ui.list.querySelectorAll(".ticket").at(-1);
const show = () => ui.list.querySelector('[data-key="held:show"]');

function closedList(t, member) {
  let data;
  t.mock.method(globalThis, "fetch", async () => Response.json({data}));
  const app = new App(core, () => {});
  app.loadIcon = async () => {};
  app.adopt([{id: project, selector: projectSelector(project), name: "Review", tickets_readable: true}], false);
  Object.assign(app.state, {surface: "project", project, expanded: new Set([triageDisclosureKey(triage)])});
  Object.assign(app.state.filters, {surface: "tickets", archived: true, status: "all", order: "manual", group: "status"});
  t.after(() => { app.main.abort(); document.activeElement = null; });
  async function refresh(revision, archived, title = "Ticket 11", middle = canceled(10)) {
    const rows = [done(9), middle, closed(11, "canceled", archived)];
    Object.assign(rows[2].ticket, {revision, title});
    data = page(rows);
    if (member) {
      for (const unit of rows) unit.ticket.triage_id = triage.id;
      rows.unshift({kind: "triage", triage: {...triage, member_count: "3", revision: "1", status_state: "mixed",
        status_name: null, archived: false, purpose: "", orchestrator: null}});
    }
    await app.main.load(revision === "1" ? "enter" : "passive");
  }
  function check(headings, archived, title = "Ticket 11") {
    assert.deepEqual(ui.list.querySelectorAll(member ? "h4" : "h2").map(h => h.textContent), headings);
    assert.deepEqual(ui.list.querySelectorAll(".ticket").map(b => b.getAttribute("aria-label").split(",")[0]),
      ["QL-9", "QL-10", "QL-11"]);
    assert.equal(lastRow().getAttribute("aria-label"), `QL-11, ${title}, Canceled${archived ? ", archived" : ""}`);
    assert.equal(Boolean(lastRow().querySelector(".row-archived-note")), archived);
    assert.equal(app.main.page.data.tickets_page.units.at(-1).ticket.archived, archived);
    assert.equal(app.main.orderedTickets.at(-1).archived, archived);
  }
  return {pane: app.main, refresh, check};
}

for (const member of [false, true]) {
  const list = member ? "expanded Triage" : "ordinary rows";
  test(`Closed refresh regroups ${list} without moving IDs and patches unchanged sections in place`, {skip}, async t => {
    const {pane, refresh, check} = closedList(t, member);
    await refresh("1", false);
    check(joined, false);
    await refresh("2", true);
    check(split, true);
    const row = lastRow(), root = ui.list.querySelector(".ticket-list-root");
    await refresh("3", true, "Updated");
    check(split, true, "Updated");
    assert.ok(row === lastRow() && root === ui.list.querySelector(".ticket-list-root"));
    assert.equal(pane.orderedTickets.at(-1).title, "Updated");
    await refresh("4", false);
    check(joined, false);
    await refresh("5", false, "Ticket 11", done(10));
    check(["Done · 2", "Canceled · 1"], false);
    assert.equal(pane.held.pendingCount, 0);
  });

  test(`Closed refresh holds ${list} until Show or release and drops superseded changes`, {skip}, async t => {
    const {pane, refresh, check} = closedList(t, member);
    await refresh("1", false);
    const row = lastRow();
    row.focus();
    pane.lastFocusedTicketKey = row.dataset.key;
    pane.held.setReason("focus", true);
    await refresh("2", true);
    check(joined, false);
    assert.ok(lastRow() === row && document.activeElement === row);
    assert.equal(pane.held.pendingCount, 1);
    show().focus();
    show().listeners.get("click")[0]();
    check(split, true);
    assert.ok(document.activeElement === lastRow());
    assert.equal(show(), null);
    await refresh("3", false);
    check(split, true);
    assert.equal(pane.held.pendingCount, 1);
    pane.held.setReason("focus", false);
    check(joined, false);
    assert.equal(pane.held.pendingCount, 0);
    pane.held.setReason("focus", true);
    await refresh("4", true);
    assert.equal(pane.held.pendingCount, 1);
    await refresh("5", false, "Restored");
    assert.equal(show(), null);
    pane.held.setReason("focus", false);
    check(joined, false, "Restored");
  });
}

test("archive changes only split status groups, including Triage groups within flat and Epic lists", () => {
  for (const group of ["status", "none", "epic"]) {
    for (const flags of [{}, {trashed: true}, {triage_id: triage.id}]) {
      const unit = archived => ({kind: "ticket", ticket: {...canceled(11).ticket, ...flags, archived}});
      const opts = {group, isNarrow: false, hasSubLine: () => false};
      const result = classifyHeldUpdate([unit(false)], [unit(true)], opts);
      const structural = !flags.trashed && (group === "status" || Boolean(flags.triage_id));
      assert.equal(result.hasStructural, structural);
      assert.equal(result.inPlace.size, structural ? 0 : 1);
    }
  }
});
