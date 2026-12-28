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
