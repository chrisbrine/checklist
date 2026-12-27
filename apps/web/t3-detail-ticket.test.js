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
const {DetailSegmentState} = await import("./detail-segments.js");
const {renderTicketDetail} = await import("./detail-ticket.js");
const {ticketDetail} = await import("./detail-view.js");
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
  assert.equal(tracker.touches(batchOf(selector, ["tickets"], ["task-A"], true)), true, "prerequisite A event refreshes B");
  assert.equal(tracker.touches(batchOf(selector, ["tickets"], ["task-B"], true)), true, "own ticket B event refreshes B");
  assert.equal(tracker.touches(batchOf(selector, ["tickets"], ["task-C"], true)), false, "unrelated ticket C ignored when complete");
  assert.equal(tracker.touches(batchOf(projectSelector("proj-other"), ["tickets"], ["task-A"], true)), false, "foreign project ignored");
  assert.equal(tracker.touches(batchOf(selector, ["policy"])), true, "policy change refreshes open ticket");
  assert.equal(tracker.touches(batchOf(selector, ["taxonomy"])), true, "taxonomy change refreshes open ticket");

  tracker.updateDetail({summary: {id: "task-B", waits_ids: ["task-A"], waits_more: true}, step: {}});
  assert.equal(tracker.touches(batchOf(selector, ["tickets"], ["task-21"], true)), true, "waits_more makes every project ticket event touch");

  tracker.updateDetail({summary: {id: "task-B", waits_ids: [], waits_more: false}, step: {}});
  tracker.updateRelations([], true);
  assert.equal(tracker.touches(batchOf(selector, ["tickets"], ["task-Z"], true)), true, "unloaded relations page refreshes");
});

test("shared change-families.json matches web ticketChangeFamilies bidirectionally", () => {
  assert.deepEqual(Object.keys(ticketChangeFamilies).sort(), changeFamilies.cases.map(r => r.family).sort());
  for (const row of changeFamilies.cases) {
    assert.deepEqual(ticketChangeFamilies[row.family], row.classes, row.family);
  }
});

test("BackStack caps at 16 records; Escape and outside-click close cleanly without losing drafts", () => {
  const stack = new BackStack();
  for (let i = 1; i <= 20; i += 1) stack.push({view: {id: `t-${i}`}});
  assert.equal(stack.items.length, 16);
  assert.equal(stack.pop().view.id, "t-20");
  assert.equal(stack.items[0].view.id, "t-5");

  const events = [];
  const fakePane = {
    view: {kind: "ticket"}, flags: {menu: true},
    textInspector: {open: true, close: () => { fakePane.textInspector.open = false; events.push("close-inspector"); }},
    segmentState: new DetailSegmentState(),
    repaint: () => events.push("repaint"), close: () => events.push("close-pane"),
    back: () => events.push("back"), selectSegment: id => events.push(`seg:${id}`),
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
    version: 1,
    capabilities: ["ticket_change", "ticket_form", "work_form", "review_form", "open_request", "place", "html_blocks"],
    place: writeTicketsPlace({project: "proj-demo", segment: "work", scrollTop: 50}),
    request: (kind, payload) => { sent.push({kind, payload}); return {}; },
  }});
  assert.equal(host.place.segment, "work");
  const opened = [];
  const pane = {host, data: {summary: {project_id: "proj-demo", id: "task-1", revision: "5"}}, openRelated: ref => opened.push(ref)};
  dispatchFactChange(pane, "priority", {getBoundingClientRect: () => ({left: 10, top: 20, width: 60, height: 28})});
  dispatchNextStep(pane, {action: "ticket_form:brief"});
  dispatchNextStep(pane, {action: "work_form:complete"});
  dispatchNextStep(pane, {action: "review_form:prepare"});
  dispatchNextStep(pane, {action: "open_request", target_id: "req-1"});
  dispatchNextStep(pane, {action: "open_ticket", target: {project_id: "proj-demo", id: "task-2"}});
  await Promise.resolve();
  assert.equal(sent.length, 5);
  assert.deepEqual(JSON.parse(sent[0].payload.anchor), {x: 10, y: 20, width: 60, height: 28});
  assert.equal(sent[1].kind, "ticket_form");
  assert.equal(sent[2].kind, "work_form");
  assert.equal(sent[3].kind, "review_form");
  assert.equal(sent[4].kind, "open_request");
  assert.equal(opened.length, 1);
});

test("no SHA-256 digest, manifest ID or raw ID leaks outside folded Details across all T0 example replies; CL-757 card sits below Links", () => {
  const detailItem = readReply("ticket-detail.json").item;
  const relations = readReply("ticket-relations.json");
  const requests = readReply("ticket-requests.json");
  const attachments = readReply("ticket-attachments-more.json");
  const earlierFiles = readReply("earlier-files.json");
  const submission = readReply("submission-detail.json").item;
  const withExt = {
    ...detailItem,
    external_refs: [{
      provider_id: "github", provider_name: "GitHub", category: "code_host", external_key: "acme/app#7", short_ref: "#7",
      url: "https://github.com/acme/app/issues/7", relation: "imported", normalized_state: "open", state_label: "Open",
      observed_at: "2026-12-26T17:40:00Z", visibility: "private",
    }],
  };
  const state = new Map([["relations", {rows: relations.rows, status: "ready"}], ["attachments", {rows: attachments.rows, status: "ready"}]]);
  const baseCtx = {metaOpen: false, state, requests, earlierFiles, submission, facetName: (k, id) => (k === "epics" ? "Shared Web" : k === "triages" ? "Pass 42" : id)};
  for (const segment of ["ticket", "files", "work"]) {
    const nodes = ticketDetail(withExt, {...baseCtx, segment});
    const text = nodes.map(n => n.textContent).join("\n");
    assert.doesNotMatch(text, /[0-9a-f]{64}/, `${segment}: no SHA-256 visible outside Details`);
    assert.doesNotMatch(text, /\btask-1\b|\bproj-demo\b|\bsub-1\b|\batt-1\b/, `${segment}: no raw internal IDs visible outside Details`);
    assert.doesNotMatch(text, /Nobody|Unassigned|No tags/, `${segment}: say each thing once`);
  }
  const ticketNodes = ticketDetail(withExt, {...baseCtx, segment: "ticket"});
  const linksIndex = ticketNodes.findIndex(n => n.classes?.has("detail-links"));
  const extIndex = ticketNodes.findIndex(n => n.classes?.has("ext-card"));
  assert.ok(linksIndex >= 0 && extIndex > linksIndex, "CL-757 external card stands below Links at top level");
  assert.equal(ticketNodes.find(n => n.classes?.has("detail-next-step")).querySelectorAll("BUTTON").length, 0, "browser next-step has zero buttons");

  const desktopNodes = renderTicketDetail(withExt, {...baseCtx, metaOpen: true, host: {available: true, can: () => true}, onNextStepAction: () => {}});
  assert.equal(desktopNodes.find(n => n.classes?.has("detail-next-step")).querySelectorAll("BUTTON").length, 1);
  assert.match(desktopNodes.map(n => n.textContent).join("\n"), /a{64}/, "expanded Details shows SHA-256");
});
