/* Detail pane, Back stack (16), Escape/outside-click, prerequisite touches(batch), T0 bridge parity & no-digest-outside-Details tests (CL-864 T3). */
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {fileURLToPath} from "node:url";
import {installDom} from "./testing/fake-dom.js";

installDom();
const {
  BackStack, TicketDependencyTracker, anchorRect, dispatchFactChange,
  dispatchNextStep, handleTicketKeydown, handleTicketOutsideClick, indexHostHandles, openRequestInInbox,
} = await import("./detail-links.js");
const {DetailPane} = await import("./detail-pane.js");
const {DetailSegmentState} = await import("./detail-segments.js");
const {renderTicketDetail} = await import("./detail-ticket.js");
const {reviewRows, ticketDetail} = await import("./detail-view.js");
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

function makePaneHarness({detailsById = {}, relationsById = {}, attachmentsById = {}, earlierById = {}, requestsById = {}, failRelations = null, place = null} = {}) {
  const navCalls = [], openedMedia = [], failed = [], readerCalls = [];
  const prevHost = globalThis.window?.__checklistHost;
  if (place !== null) globalThis.window.__checklistHost = {version: 1, capabilities: ["place"], place, request: () => ({})};
  const app = {
    state: {projects: [{id: "proj-demo", selector}], surface: "project", project: "proj-demo", selected: null, inbox: {status: "open", project: "", text: ""}},
    main: {singleKeyShortcuts: true, filterPop: {isOpen: false}, viewPop: {isOpen: false}, selection: {active: false}, render: () => {}},
    inspector: {open: false, close() { this.open = false; }},
    onFailed: err => failed.push(err),
    facetName: (k, _, id) => (k === "epics" ? "Shared Web" : id),
    media: () => ({selector, shelf: {image: () => null}, open: (items, idx, trig, mode) => openedMedia.push({items, idx, trig, mode})}),
    go: nav => { navCalls.push({nav, inbox: {...app.state.inbox}}); pane.clear(); },
    run: (_, fn) => fn(new AbortController().signal),
    reader: {
      json: async (path, decoder) => {
        readerCalls.push({path, decoder});
        const id = path.split("/tickets/")[1]?.split("/")[0]?.split("?")[0];
        if (decoder === "decodeTicketDetail") return {data: {item: detailsById[id] ?? readReply("ticket-detail.json").item}};
        if (decoder === "decodeTicketRequests") return {data: requestsById[id] ?? {rows: []}};
        if (decoder === "decodeEarlierFiles") return {data: earlierById[id] ?? {rows: []}};
        return {data: {rows: []}};
      },
      page: async (build, cursor, decoder) => {
        const path = build(cursor);
        readerCalls.push({path, decoder});
        const id = path.split("/tickets/")[1]?.split("/")[0]?.split("?")[0];
        if (decoder === "decodeTicketRelations") {
          if (failRelations?.()) throw failRelations();
          return {data: relationsById[id] ?? {rows: [], has_more: false, next_cursor: null}, reset: false};
        }
        if (decoder === "decodeTicketAttachments") {
          return {data: attachmentsById[id] ?? readReply("ticket-attachments-more.json"), reset: false};
        }
        return {data: {rows: [], has_more: false, next_cursor: null}, reset: false};
      },
    },
  };
  const pane = new DetailPane(app);
  if (place !== null) globalThis.window.__checklistHost = prevHost;
  return {pane, app, navCalls, openedMedia, failed, readerCalls};
}

test("Back preserves all 16 related tickets; Escape consumes once and respects singleKeyShortcuts (F01, F02)", async () => {
  const detailsById = {};
  for (let i = 0; i <= 17; i += 1) {
    const base = readReply("ticket-detail.json").item;
    detailsById[`t-${i}`] = {...base, summary: {...base.summary, id: `t-${i}`, key: `CL-${i}`, title: `Ticket ${i}`}};
  }
  const {pane, app} = makePaneHarness({detailsById});
  await pane.show({kind: "ticket", project: "proj-demo", id: "t-0", title: "CL-0"}, "ticket:0");
  for (let i = 1; i <= 17; i += 1) await pane.openRelated({project_id: "proj-demo", id: `t-${i}`, key: `CL-${i}`, title: `Ticket ${i}`});
  assert.equal(pane.view.id, "t-17");
  assert.equal(pane.history.items.length, 16);
  for (let i = 16; i >= 1; i -= 1) {
    await pane.back();
    assert.equal(pane.view.id, `t-${i}`, `back should reach t-${i} without clearing remaining stack`);
  }
  assert.equal(pane.canBack, false);
  await pane.back();
  assert.equal(pane.view, null, "final Back closes detail");

  await pane.show({kind: "ticket", project: "proj-demo", id: "t-0", title: "CL-0"}, "ticket:0");
  pane.flags.menu = true;
  let stopped = 0;
  handleTicketKeydown(pane, {key: "Escape", preventDefault() {}, stopPropagation() { stopped += 1; }, stopImmediatePropagation() { stopped += 1; }});
  assert.equal(pane.flags.menu, false, "Escape closes menu");
  assert.equal(pane.view?.id, "t-0", "ticket remains open after closing menu");
  assert.equal(stopped, 2, "Escape stops propagation so window list handler does not also close ticket");

  app.main.filterPop.isOpen = true;
  handleTicketKeydown(pane, {key: "Escape", preventDefault() {}, stopPropagation() {}});
  assert.equal(pane.view?.id, "t-0", "Escape yields to open list popover instead of closing ticket");
  app.main.filterPop.isOpen = false;

  app.main.singleKeyShortcuts = false;
  handleTicketKeydown(pane, {key: "3", target: {tagName: "DIV"}, preventDefault() {}});
  assert.equal(pane.segmentState.activeFor("ticket"), "ticket", "single-key 3 ignored when preference is off");
  app.main.singleKeyShortcuts = true;
  handleTicketKeydown(pane, {key: "3", target: {tagName: "DIV"}, preventDefault() {}});
  assert.equal(pane.segmentState.activeFor("ticket"), "files", "single-key 3 opens Files when preference is on");
});

test("restored Files loads attachments, surfaces errors/Load more and removes Inspect on missing files (F03)", async () => {
  const {pane, readerCalls} = makePaneHarness({
    place: writeTicketsPlace({project: "proj-demo", segment: "files"}),
    attachmentsById: {
      "task-1": {
        rows: [
          ...readReply("ticket-attachments-more.json").rows,
          {id: "att-miss", project_id: "proj-demo", task_id: "task-1", version: "1", sha256: "c".repeat(64),
            media_type: "text/plain", display_name: "gone.txt", preview_available: false, availability: "missing", size: "120"},
        ],
        has_more: true, next_cursor: "att-page-2",
      },
    },
    earlierById: {"task-1": readReply("earlier-files.json")},
  });
  await pane.show({kind: "ticket", project: "proj-demo", id: "task-1", title: "CL-101"}, "ticket:1");
  assert.ok(readerCalls.some(c => c.decoder === "decodeTicketAttachments"), "restored files segment fetches attachments on enter");
  assert.ok(pane.paths().some(p => p.includes("/attachments")), "paths() includes attachments for active files segment");
  const body = globalThis.document.getElementById("detail-body");
  assert.match(body.textContent, /layout-check\.txt/, "real attachment renders");
  assert.doesNotMatch(body.textContent, /No files linked\./, "never shows false empty state");
  const byKey = (root, key) => root.querySelectorAll("BUTTON").find(b => b.dataset?.key === key) ?? null;
  assert.ok(byKey(body, "more:attachments"), "Load more button renders when next cursor exists");
  assert.ok(byKey(body, "text:att-1"), "available text file offers Inspect");
  assert.equal(byKey(body, "text:att-miss"), null, "missing file does not offer Inspect");

  readerCalls.length = 0;
  await pane.load("passive");
  assert.ok(readerCalls.some(c => c.decoder === "decodeTicketAttachments"), "passive refresh refreshes active Files segment");

  const errNodes = renderTicketDetail(readReply("ticket-detail.json").item, {
    segment: "files", onSegment: () => {},
    state: new Map([["attachments", {rows: [], next: null, status: "error", error: "Temporary failure"}]]),
  });
  const errText = errNodes.map(n => n.textContent).join("\n");
  assert.match(errText, /Temporary failure/);
  assert.doesNotMatch(errText, /No files linked\./);
});

test("failed relations refresh keeps known dependencies, stays incomplete and triggers retry (F04)", async () => {
  let fail = false;
  const relRow = {id: "rel-1", project_id: "proj-demo", source_id: "task-1", target_id: "task-99", relation: "blocks",
    required: true, state: "open", other: {id: "task-99", project_id: "proj-demo", key: "CL-99", title: "Linked", status_name: "Queued", status_category: "queued"}};
  const {pane, failed} = makePaneHarness({
    relationsById: {"task-1": {rows: [relRow], has_more: false, next_cursor: null}},
    failRelations: () => (fail ? new TemporaryReadFailure() : null),
  });
  await pane.show({kind: "ticket", project: "proj-demo", id: "task-1", title: "CL-101"}, "ticket:1");
  assert.equal(pane.touches(batchOf(selector, ["tickets"], ["task-99"], true)), true, "loaded related ticket touches");
  assert.equal(pane.touches(batchOf(selector, ["tickets"], ["task-other"], true)), false, "unrelated ticket ignored when complete");

  fail = true;
  await assert.rejects(() => pane.load("passive"), TemporaryReadFailure);
  assert.equal(pane.deps.dependencyIds().has("task-99"), true, "known dependency preserved after failure");
  assert.equal(pane.deps.relationsLoaded, false, "relations marked incomplete");
  assert.equal(pane.touches(batchOf(selector, ["tickets"], ["task-99"], true)), true, "failed relations read still touches related ticket");
  assert.equal(pane.sections.get("relations").rows.length, 1, "previously rendered link rows kept");
  assert.equal(pane.sections.get("relations").status, "error");

  await pane.load("enter");
  assert.ok(failed.some(e => e instanceof TemporaryReadFailure), "enter failure schedules retry via app.onFailed");
});

test("tabpanels match all four aria-controls and Acceptance Source + embedded media open only authorized files (F11, F12)", async () => {
  const {pane, openedMedia} = makePaneHarness({
    attachmentsById: {
      "task-1": {
        rows: [
          {id: "att-img", project_id: "proj-demo", task_id: "task-1", version: "1", sha256: "d".repeat(64),
            media_type: "image/png", display_name: "shot.png", preview_available: false, availability: "available", size: "512"},
        ],
        has_more: false, next_cursor: null,
      },
    },
  });
  await pane.show({kind: "ticket", project: "proj-demo", id: "task-1", title: "CL-101"}, "ticket:1");
  const body = globalThis.document.getElementById("detail-body");
  const tabs = body.querySelectorAll("BUTTON").filter(b => b.getAttribute("role") === "tab");
  assert.equal(tabs.length, 4);
  const panels = body.querySelectorAll("DIV").filter(d => d.getAttribute("role") === "tabpanel");
  for (const tab of tabs) {
    const panelId = tab.getAttribute("aria-controls");
    const panel = panels.find(d => d.getAttribute("id") === panelId);
    assert.ok(panel, `panel ${panelId} must exist for tab ${tab.getAttribute("id")}`);
    assert.equal(panel.getAttribute("aria-labelledby"), tab.getAttribute("id"));
  }
  const mediaEnv = JSON.stringify({
    schema_version: 1,
    blocks: [{block_id: "m1", type: "media", fallback: "Attached screenshot", attachment_ref: {attachment_id: "att-img", sha256: "d".repeat(64), representation: "original"}}],
  });
  pane.data = {...readReply("ticket-detail.json").item, brief: "Attached screenshot", content_json: mediaEnv, acceptance: [{id: "acc-1", text: "Acceptance text with source", content_json: null}]};
  pane.repaint();
  const findBtn = key => body.querySelectorAll("BUTTON").find(b => b.dataset?.key === key) ?? null;
  assert.ok(findBtn("source:acceptance:acc-1"), "Acceptance item exposes Source disclosure");
  const mediaBtn = findBtn("rich-media:att-img");
  assert.ok(mediaBtn, "Stored media block renders Inspect attachment button");
  assert.equal(await pane.openEmbeddedMedia({attachmentId: "att-img", sha256: "d".repeat(64)}, mediaBtn), true);
  assert.equal(openedMedia.length, 1);
  assert.equal(openedMedia[0].items[0].sha256, "d".repeat(64));
  assert.equal(await pane.openEmbeddedMedia({attachmentId: "att-img", sha256: "e".repeat(64)}, mediaBtn), false, "mismatched SHA-256 is refused");
  assert.equal(openedMedia.length, 1);
});

test("Work folds verification info and Request buttons carry project, status and request ID to Needs You (F05, F06)", async () => {
  const reqs = readReply("ticket-requests.json").rows;
  const {pane, navCalls} = makePaneHarness({requestsById: {"task-1": {rows: reqs}}});
  await pane.show({kind: "ticket", project: "proj-demo", id: "task-1", title: "CL-101"}, "ticket:1");

  const reviewNodes = reviewRows(readReply("ticket-review.json").rows);
  const detailsEls = reviewNodes.flatMap(n => n.querySelectorAll("DETAILS"));
  assert.ok(detailsEls.length >= 2, "gate and finding each fold technical metadata in <details>");
  for (const d of detailsEls) assert.equal(Boolean(d.getAttribute("open")), false, "Verification info starts collapsed");
  const visibleOutsideDetails = node => {
    if (node.tagName === "DETAILS") return "";
    return node.childNodes?.length ? node.childNodes.map(visibleOutsideDetails).join(" ") : (node.textContent ?? "");
  };
  const outsideText = reviewNodes.map(visibleOutsideDetails).join("\n");
  assert.doesNotMatch(outsideText, /\bsub-1\b|aaaaaaaaaaaa|Revision/i, "technical metadata must stay inside collapsed Verification info");
  assert.match(outsideText, /Auditor/, "human reviewer remains visible");

  openRequestInInbox(pane, reqs[0]);
  assert.deepEqual(navCalls.at(-1).inbox, {status: "open", project: "proj-demo", text: ""});
  assert.deepEqual([pane.view.kind, pane.view.project, pane.view.id], ["request", "proj-demo", "req-1"]);
  openRequestInInbox(pane, reqs[1]);
  assert.deepEqual(navCalls.at(-1).inbox, {status: "answered", project: "proj-demo", text: ""});
  assert.deepEqual([pane.view.kind, pane.view.project, pane.view.id], ["request", "proj-demo", "req-0"]);
});
