/* Detail pane, Back stack (16), Escape/outside-click, prerequisite touches(batch), T0 bridge parity & no-digest-outside-Details tests (CL-864 T3). */
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {fileURLToPath} from "node:url";
import {installDom} from "./testing/fake-dom.js";

installDom();
const {
  BackStack, TicketDependencyTracker, anchorRect, dispatchFactChange,
  dispatchNextStep, handleTicketKeydown, handleTicketOutsideClick, indexHostHandles,
} = await import("./detail-links.js");
const {DetailPane} = await import("./detail-pane.js");
const {DetailSegmentState} = await import("./detail-segments.js");
const {renderTicketDetail} = await import("./detail-ticket.js");
const {ticketDetail} = await import("./detail-view.js");
const {TemporaryReadFailure} = await import("./read.js");
const {projectSelector} = await import("./routes.js");
const {TicketHost, writeTicketsPlace} = await import("./ticket-intents.js");
const {ticketChangeFamilies} = await import("./ticket-routes.js");

const sharedDir = fileURLToPath(new URL("../macos/Tests/Shared/", import.meta.url));
const changeFamilies = JSON.parse(readFileSync(`${sharedDir}change-families.json`, "utf8"));
const repliesDir = fileURLToPath(new URL("../../server/crates/checklist-web-core/tests/ticket-replies/", import.meta.url));
const readReply = name => JSON.parse(readFileSync(`${repliesDir}${name}`, "utf8")).data;
const selector = projectSelector("proj-demo");

function batchOf(projSelector, classes, ticketIds = null, complete = true) {
  const changes = new Map([[projSelector, new Set(classes)]]);
  const tickets = ticketIds ? new Map([[projSelector, new Map(ticketIds.map(id => [id, "2"]))]]) : new Map();
  const ticketScopeComplete = ticketIds ? new Map([[projSelector, complete]]) : new Map();
  return {all: false, changes, tickets, ticketScopeComplete};
}

test("TicketDependencyTracker implements all four prerequisite proof cases and ignores unrelated tickets when complete", () => {
  const tracker = new TicketDependencyTracker();
  tracker.reset("proj-demo", "task-B");
  assert.equal(tracker.touches(batchOf(selector, ["tickets"], ["task-A"], true)), true, "still loading must refresh");
  tracker.updateDetail({summary: {id: "task-B", waits_ids: ["task-A"], waits_more: false}, step: {waits_for: {id: "task-A"}}});
  tracker.updateRelations([{source_id: "task-B", target_id: "task-A", other: {id: "task-A"}}], false);
  assert.equal(tracker.touches(batchOf(selector, ["tickets"], ["task-A"], true)), true);
  assert.equal(tracker.touches(batchOf(selector, ["tickets"], ["task-B"], true)), true);
  assert.equal(tracker.touches(batchOf(selector, ["tickets"], ["task-C"], true)), false);
  assert.equal(tracker.touches(batchOf(projectSelector("proj-other"), ["tickets"], ["task-A"], true)), false);
  assert.equal(tracker.touches(batchOf(selector, ["policy"])), true);
  assert.equal(tracker.touches(batchOf(selector, ["taxonomy"])), true);
  tracker.updateDetail({summary: {id: "task-B", waits_ids: ["task-A"], waits_more: true}, step: {}});
  assert.equal(tracker.touches(batchOf(selector, ["tickets"], ["task-21"], true)), true);
  tracker.updateDetail({summary: {id: "task-B", waits_ids: [], waits_more: false}, step: {}});
  tracker.updateRelations([], true);
  assert.equal(tracker.touches(batchOf(selector, ["tickets"], ["task-Z"], true)), true);
});

test("shared change-families.json matches web ticketChangeFamilies bidirectionally", () => {
  assert.deepEqual(Object.keys(ticketChangeFamilies).sort(), changeFamilies.cases.map(r => r.family).sort());
  for (const row of changeFamilies.cases) assert.deepEqual(ticketChangeFamilies[row.family], row.classes, row.family);
});

test("BackStack caps at 16 records; Escape and outside-click close cleanly without losing drafts", () => {
  const stack = new BackStack();
  for (let i = 1; i <= 20; i += 1) stack.push({view: {id: `t-${i}`}});
  assert.deepEqual([stack.items.length, stack.pop().view.id, stack.items[0].view.id], [16, "t-20", "t-5"]);
  const events = [];
  const fakePane = {
    view: {kind: "ticket"}, flags: {menu: true},
    textInspector: {open: true, close: () => { fakePane.textInspector.open = false; events.push("close-inspector"); }},
    segmentState: new DetailSegmentState(), repaint: () => events.push("repaint"),
    close: () => events.push("close-pane"), back: () => events.push("back"), selectSegment: id => events.push(`seg:${id}`),
  };
  handleTicketKeydown(fakePane, {key: "Escape"});
  handleTicketKeydown(fakePane, {key: "Escape"});
  handleTicketKeydown(fakePane, {key: "Escape"});
  handleTicketKeydown(fakePane, {key: "[", metaKey: true});
  handleTicketKeydown(fakePane, {key: "3", target: {tagName: "DIV"}});
  assert.deepEqual(events, ["repaint", "close-inspector", "close-pane", "back", "seg:files"]);
  const outsideClosed = [];
  const p2 = {view: {kind: "ticket"}, close: () => outsideClosed.push("closed")};
  handleTicketOutsideClick(p2, {target: {closest: () => ({tagName: "BUTTON"})}});
  assert.equal(outsideClosed.length, 0);
  handleTicketOutsideClick(p2, {target: {closest: () => null}});
  assert.equal(outsideClosed.length, 1);
});

test("T0 669f7911c bridge alignment: handles JSON string, anchor {x,y,width,height}, next-step intents and place segment", async () => {
  const handle = "0123456789abcdef0123456789abcdef";
  const fromSurface = indexHostHandles({handles: JSON.stringify({links: [{url: "https://example.com/a", handle}], files: [], earlier_files: []})});
  assert.equal(fromSurface.get("https://example.com/a"), handle);
  assert.deepEqual(anchorRect({getBoundingClientRect: () => ({left: 12.5, top: 24.25, width: 90, height: 32})}), {x: 12.5, y: 24.25, width: 90, height: 32});
  const sent = [];
  const host = new TicketHost({__checklistHost: {
    version: 1, capabilities: ["ticket_change", "ticket_form", "work_form", "review_form", "open_request", "place", "html_blocks"],
    place: writeTicketsPlace({project: "proj-demo", segment: "work", scrollTop: 50}),
    request: (kind, payload) => { sent.push({kind, payload}); return {}; },
  }});
  assert.equal(host.place.segment, "work");
  const opened = [], pane = {host, data: {summary: {project_id: "proj-demo", id: "task-1", revision: "5"}}, openRelated: ref => opened.push(ref)};
  dispatchFactChange(pane, "priority", {getBoundingClientRect: () => ({left: 10, top: 20, width: 60, height: 28})});
  dispatchNextStep(pane, {action: "ticket_form:brief"});
  dispatchNextStep(pane, {action: "work_form:complete"});
  dispatchNextStep(pane, {action: "review_form:prepare"});
  dispatchNextStep(pane, {action: "open_request", target_id: "req-1"});
  dispatchNextStep(pane, {action: "open_ticket", target: {project_id: "proj-demo", id: "task-2"}});
  await Promise.resolve();
  assert.deepEqual(sent.map(s => s.kind), ["ticket_change", "ticket_form", "work_form", "review_form", "open_request"]);
  assert.deepEqual(JSON.parse(sent[0].payload.anchor), {x: 10, y: 20, width: 60, height: 28});
  assert.equal(opened.length, 1);
});

test("Mark Ready opens readiness for owners and the existing status panel for embedded hosts", () => {
  const calls = [];
  const host = {can: () => true, ask: async (kind, args) => calls.push([kind, args.what])};
  const pane = {host, data: {summary: {project_id: "demo", id: "task-1", revision: "5"}}};
  const step = {action: "ticket_change:status", kind: "draft_with_brief"};
  dispatchNextStep(pane, step);
  host.owner = {active: true};
  dispatchNextStep(pane, step);
  dispatchNextStep(pane, {...step, kind: "blocked"});
  assert.deepEqual(calls, [["ticket_change", "status"], ["ticket_change", "readiness"], ["ticket_change", "status"]]);
});

test("no SHA-256 digest, manifest ID or raw ID leaks outside folded Details across all T0 example replies; CL-757 card sits below Links", () => {
  const detailItem = readReply("ticket-detail.json").item;
  const withExt = {
    ...detailItem,
    external_refs: [{
      provider_id: "github", provider_name: "GitHub", category: "code_host", external_key: "acme/app#7", short_ref: "#7",
      url: "https://github.com/acme/app/issues/7", relation: "imported", normalized_state: "open", state_label: "Open",
      observed_at: "2026-12-26T17:40:00Z", visibility: "private",
    }],
  };
  const state = new Map([["relations", {rows: readReply("ticket-relations.json").rows, status: "ready"}], ["attachments", {rows: readReply("ticket-attachments-more.json").rows, status: "ready"}]]);
  const baseCtx = {metaOpen: false, state, requests: readReply("ticket-requests.json"), earlierFiles: readReply("earlier-files.json"),
    submission: readReply("submission-detail.json").item, facetName: (k, id) => (k === "epics" ? "Shared Web" : k === "triages" ? "Pass 42" : id)};
  for (const segment of ["ticket", "files", "work"]) {
    const text = ticketDetail(withExt, {...baseCtx, segment}).map(n => n.textContent).join("\n");
    assert.doesNotMatch(text, /[0-9a-f]{64}/, `${segment}: no SHA-256 visible outside Details`);
    assert.doesNotMatch(text, /\btask-1\b|\bproj-demo\b|\bsub-1\b|\batt-1\b/, `${segment}: no raw IDs visible outside Details`);
    assert.doesNotMatch(text, /Nobody|Unassigned|No tags/, `${segment}: say each thing once`);
  }
  const ticketNodes = ticketDetail(withExt, {...baseCtx, segment: "ticket"});
  assert.ok(ticketNodes.findIndex(n => n.classes?.has("ext-card")) > ticketNodes.findIndex(n => n.classes?.has("detail-links")));
  assert.equal(ticketNodes.find(n => n.classes?.has("detail-next-step")).querySelectorAll("BUTTON").length, 0);
  const desktopNodes = renderTicketDetail(withExt, {...baseCtx, metaOpen: true, host: {available: true, can: () => true}, onNextStepAction: () => {}});
  assert.equal(desktopNodes.find(n => n.classes?.has("detail-next-step")).querySelectorAll("BUTTON").length, 1);
  assert.match(desktopNodes.map(n => n.textContent).join("\n"), /a{64}/);
});

test("the ticket menu keeps editing and project settings even when an old host advertises page switching", () => {
  const calls = [], host = new TicketHost({__checklistHost: {
    version: 1, capabilities: ["ticket_form", "native_sheet", "native_page"],
    async request(kind, args) { calls.push([kind, args]); },
  }});
  const detail = readReply("ticket-detail.json").item;
  const nodes = renderTicketDetail(detail, {host, menuOpen: true});
  const menu = nodes.find(node => node.getAttribute("role") === "menu");
  const buttons = menu.querySelectorAll("button");
  assert.deepEqual(buttons.map(button => button.dataset.key),
    ["edit-form:title", "edit-form:links", "edit-form:archive", "menu:settings"]);
  buttons.at(-1).listeners.get("click")[0]();
  assert.deepEqual(calls, [["native_sheet", {project_id: detail.summary.project_id, sheet: "project_settings"}]]);
});

function makeCorePane({detailsById = {}, relationsById = {}, failRelations = null} = {}) {
  const failed = [];
  const app = {
    state: {projects: [{id: "proj-demo", selector}], surface: "project", project: "proj-demo", selected: null, inbox: {status: "open", project: "", text: ""}},
    main: {singleKeyShortcuts: true, filterPop: {isOpen: false}, viewPop: {isOpen: false}, selection: {active: false}, render: () => {}},
    inspector: {open: false, close() { this.open = false; }}, onFailed: err => failed.push(err), facetName: () => "Shared Web",
    media: () => ({selector, shelf: {image: () => null}, open: () => {}}), go: () => {}, run: (_, fn) => fn(new AbortController().signal),
    reader: {
      json: async (path, decoder) => {
        const id = path.split("/tickets/")[1]?.split("/")[0]?.split("?")[0];
        return {data: decoder === "decodeTicketDetail" ? {item: detailsById[id] ?? readReply("ticket-detail.json").item} : {rows: []}};
      },
      page: async (build, cursor, decoder) => {
        const id = build(cursor).split("/tickets/")[1]?.split("/")[0]?.split("?")[0];
        if (decoder === "decodeTicketRelations") {
          if (failRelations?.()) throw failRelations();
          return {data: relationsById[id] ?? {rows: [], has_more: false, next_cursor: null}, reset: false};
        }
        return {data: {rows: [], has_more: false, next_cursor: null}, reset: false};
      },
    },
  };
  return {pane: new DetailPane(app), app, failed};
}

test("Back preserves all 16 related tickets; Escape consumes once and respects singleKeyShortcuts (F01, F02)", async () => {
  const detailsById = {}, base = readReply("ticket-detail.json").item;
  for (let i = 0; i <= 17; i += 1) detailsById[`t-${i}`] = {...base, summary: {...base.summary, id: `t-${i}`, key: `CL-${i}`, title: `Ticket ${i}`}};
  const {pane, app} = makeCorePane({detailsById});
  await pane.show({kind: "ticket", project: "proj-demo", id: "t-0", title: "CL-0"}, "ticket:0");
  for (let i = 1; i <= 17; i += 1) await pane.openRelated({project_id: "proj-demo", id: `t-${i}`, key: `CL-${i}`, title: `Ticket ${i}`});
  assert.deepEqual([pane.view.id, pane.history.items.length], ["t-17", 16]);
  for (let i = 16; i >= 1; i -= 1) { await pane.back(); assert.equal(pane.view.id, `t-${i}`); }
  await pane.back();
  assert.equal(pane.view, null);

  await pane.show({kind: "ticket", project: "proj-demo", id: "t-0", title: "CL-0"}, "ticket:0");
  pane.flags.menu = true;
  let stopped = 0;
  handleTicketKeydown(pane, {key: "Escape", preventDefault() {}, stopPropagation() { stopped += 1; }, stopImmediatePropagation() { stopped += 1; }});
  assert.deepEqual([pane.flags.menu, pane.view?.id, stopped], [false, "t-0", 2]);
  app.main.filterPop.isOpen = true;
  handleTicketKeydown(pane, {key: "Escape", preventDefault() {}, stopPropagation() {}});
  assert.equal(pane.view?.id, "t-0");
  app.main.filterPop.isOpen = false;
  app.main.singleKeyShortcuts = false;
  handleTicketKeydown(pane, {key: "3", target: {tagName: "DIV"}, preventDefault() {}});
  assert.equal(pane.segmentState.activeFor("ticket"), "ticket");
  app.main.singleKeyShortcuts = true;
  handleTicketKeydown(pane, {key: "3", target: {tagName: "DIV"}, preventDefault() {}});
  assert.equal(pane.segmentState.activeFor("ticket"), "files");
});

test("failed relations refresh keeps known dependencies, stays incomplete and triggers retry (F04)", async () => {
  let fail = false;
  const relRow = {id: "rel-1", project_id: "proj-demo", source_id: "task-1", target_id: "task-99", relation: "blocks",
    required: true, state: "open", other: {id: "task-99", project_id: "proj-demo", key: "CL-99", title: "Linked", status_name: "Queued", status_category: "queued"}};
  const {pane, failed} = makeCorePane({relationsById: {"task-1": {rows: [relRow], has_more: false, next_cursor: null}}, failRelations: () => (fail ? new TemporaryReadFailure() : null)});
  await pane.show({kind: "ticket", project: "proj-demo", id: "task-1", title: "CL-101"}, "ticket:1");
  assert.equal(pane.touches(batchOf(selector, ["tickets"], ["task-99"], true)), true);
  assert.equal(pane.touches(batchOf(selector, ["tickets"], ["task-other"], true)), false);
  fail = true;
  await assert.rejects(() => pane.load("passive"), TemporaryReadFailure);
  assert.deepEqual([pane.deps.dependencyIds().has("task-99"), pane.deps.relationsLoaded, pane.sections.get("relations").rows.length, pane.sections.get("relations").status], [true, false, 1, "error"]);
  assert.equal(pane.touches(batchOf(selector, ["tickets"], ["task-99"], true)), true);
  await pane.load("enter");
  assert.ok(failed.some(e => e instanceof TemporaryReadFailure));
});
