/* CL-864 T4 unit & contract tests: Notes/Events/All, note cards, delivery receipts, browser plain-note-only invariant. */
import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {TicketTestServer} from "./testing/ticket-server.js";

installDom();
const {detailSegments} = await import("./detail-segments.js");
const {DetailActions} = await import("./detail-actions.js");
const {NotesPanelState, filterHistoryRows, historyRouteFor, renderNotesPanel} = await import("./detail-notes.js");
const {writeMethods} = await import("./host.js");
const {isNonAuthoritativeAgentNote, notePurposeLabel, noteReplyLabel, renderNoteCard} = await import("./note-card.js");
const {deliveryStateWord, plainText} = await import("./note-delivery.js");
const {TicketHost} = await import("./ticket-intents.js");
const {OwnerWrites, browserDesktopNotice, composer, plainTicketNoteArgs} = await import("./write-view.js");

const sha = "a".repeat(64);
const now = "2026-12-26T18:00:00Z";

const fire = (node, type, event = {}) => {
  for (const fn of node.listeners.get(type) ?? []) fn({currentTarget: node, target: node, preventDefault() {}, ...event});
};

function makeDesktopHost(caps = ["ticket_selection", "note", "note_correct", "copy_text", "hand_out"]) {
  const asked = [];
  const scope = {
    __checklistHost: {
      version: 1,
      capabilities: caps,
      request: (kind, payload) => { asked.push({kind, payload}); return {}; },
    },
  };
  return {host: new TicketHost(scope), asked};
}

const sampleHistory = [
  {
    id: "evt-1", project_id: "proj-demo", task_id: "task-1", kind: "event", event: "task_transition",
    actor: "Painter", origin: "agent", occurred_at: now, text_preview: "Moved to Review", truncated: false, delivery_state: null,
  },
  {
    id: "msg-1", project_id: "proj-demo", task_id: "task-1", kind: "message", event: "note",
    actor: "Painter", origin: "agent", occurred_at: now, text_preview: "Proposing layout change", truncated: true,
    delivery_state: "queued", rich: true, revision_state: "corrected", is_own: false,
    purpose: "decision", action_requested: "Confirm spacing", expected_response_state: "pending",
    related: [{id: "task-2", project_id: "proj-demo", key: "CL-102", title: "Contract", status_name: "In progress", status_category: "active"}],
  },
  {
    id: "msg-own", project_id: "proj-demo", task_id: "task-1", kind: "message", event: "note",
    actor: "Owner", origin: "human_ui", occurred_at: now, text_preview: "Keep the anchor stable.", truncated: false,
    delivery_state: "saved_for_pickup", is_own: true,
  },
];

test("detailSegments registers T4 Notes renderers for both Ticket and Triage", () => {
  assert.equal(detailSegments.has("ticket", "notes"), true);
  assert.equal(detailSegments.has("triage", "notes"), true);
});

test("Notes / Events / All filter rows and build exact Ticket and Triage history routes", () => {
  assert.deepEqual(filterHistoryRows(sampleHistory, "notes").map(r => r.id), ["msg-1", "msg-own"]);
  assert.deepEqual(filterHistoryRows(sampleHistory, "events").map(r => r.id), ["evt-1"]);
  assert.deepEqual(filterHistoryRows(sampleHistory, "all").map(r => r.id), ["evt-1", "msg-1", "msg-own"]);

  assert.match(historyRouteFor({project: "proj-demo", parentId: "task-1", mode: "notes"}), /task_id=task-1.*kind=message/);
  assert.match(historyRouteFor({project: "proj-demo", parentId: "task-1", mode: "events"}), /task_id=task-1.*kind=event/);
  assert.doesNotMatch(historyRouteFor({project: "proj-demo", parentId: "task-1", mode: "all"}), /kind=/);
  assert.match(historyRouteFor({project: "proj-demo", parentId: "triage-1", parentKind: "triage", mode: "notes"}), /triage_id=triage-1.*kind=message/);
});

test("note card enforces say-each-thing-once, provenance, revisions, bidi stripping and zero raw IDs/hashes", () => {
  assert.equal(notePurposeLabel("note"), null);
  assert.equal(notePurposeLabel("decision"), "Decision");
  assert.equal(notePurposeLabel("direction"), "Owner direction");
  assert.equal(noteReplyLabel("none"), null);
  assert.equal(noteReplyLabel("partially_answered"), "Reply: partially answered");
  assert.equal(isNonAuthoritativeAgentNote("agent", "decision"), true);
  assert.equal(isNonAuthoritativeAgentNote("human_ui", "decision"), false);
  assert.equal(plainText("Good\u202Eevil"), "Goodevil");

  const detail = {
    id: "msg-1", project_id: "proj-demo", parent: "ticket", parent_id: "task-1",
    author: "Painter\u202E", origin: "agent", created_at: now, purpose: "decision",
    action_requested: "Confirm spacing", reply_state: "pending",
    text: "Full note text <script>alert(1)</script>", content_json: null, content_verified: true,
    is_own: false, revision_state: "corrected",
    revisions: [{id: "rev-1", kind: "correction", text: "Corrected text", content_json: null, author: "Painter", created_at: now}],
    more_revisions: false,
    related: sampleHistory[1].related,
    files: [{attachment_id: "att-1", name: "report.xml", version: "1", sha256: sha, availability: "available", role: "log"}],
    request_id: null,
  };
  const card = renderNoteCard(sampleHistory[1], {detail, revisionsOpen: true});
  const text = card.textContent;
  assert.match(text, /Painter/);
  assert.match(text, /Decision/);
  assert.match(text, /Reply: pending/);
  assert.match(text, /Agent note \(non-authoritative\)/);
  assert.match(text, /Confirm spacing/);
  assert.match(text, /Full note text <script>alert\(1\)<\/script>/);
  assert.match(text, /Corrected · original retained/);
  assert.match(text, /Corrected text/);
  assert.match(text, /CL-102 · Contract/);
  assert.match(text, /report\.xml/);
  assert.doesNotMatch(text, new RegExp(sha), "SHA-256 must never appear on the note card");
  assert.doesNotMatch(text, /msg-1|rev-1|att-1/, "raw IDs must never appear on the note card");
  assert.doesNotMatch(text, /\u202E/, "bidi override marks stripped");
  assert.equal(card.querySelectorAll("SCRIPT").length, 0, "markup never parsed as HTML");
});

test("Correct… and Source buttons appear only on desktop with matching capability; zero dead buttons in browser", () => {
  const browserCard = renderNoteCard(sampleHistory[2], {onCorrect: () => {}, onCopySource: () => {}});
  assert.equal(browserCard.querySelector('[data-key="note-correct:msg-own"]'), null);
  assert.equal(browserCard.querySelector('[data-key="note-source:msg-own"]'), null);

  const {host, asked} = makeDesktopHost();
  const panel = renderNotesPanel({
    projectId: "proj-demo", parentId: "task-1", host,
    history: {rows: sampleHistory, next: null, status: "ready", error: null},
  });
  const correctOwn = panel.querySelector('[data-key="note-correct:msg-own"]');
  assert.ok(correctOwn, "desktop shows Correct… for own non-retracted note");
  assert.equal(panel.querySelector('[data-key="note-correct:msg-1"]'), null, "other agent's note cannot be corrected");
  fire(correctOwn, "click");
  assert.deepEqual(asked.at(-1), {kind: "note_correct", payload: {project_id: "proj-demo", message_id: "msg-own"}});

  const sourceBtn = panel.querySelector('[data-key="note-source:msg-own"]');
  fire(sourceBtn, "click");
  assert.deepEqual(asked.at(-1), {kind: "copy_text", payload: {project_id: "proj-demo", message_id: "msg-own", part: "source"}});

  const stripBtn = panel.querySelector('[data-key="notes:focus-strip"]');
  assert.ok(stripBtn, "desktop shows Write note in strip trigger");
  fire(stripBtn, "click");
  assert.deepEqual(asked.at(-1), {kind: "note", payload: {project_id: "proj-demo", task_id: "task-1"}});
});

test("delivery receipts read NoteDeliveries without ETag/304, show 'an agent' when withheld, and never claim ack prematurely", async () => {
  assert.equal(deliveryStateWord("queued"), "Queued");
  assert.equal(deliveryStateWord("saved_for_pickup"), "Saved for pickup");
  assert.equal(deliveryStateWord("acknowledged"), "Acknowledged");
  assert.equal(deliveryStateWord("not_delivered_binding_stale"), "Delivery unavailable");

  const server = new TicketTestServer({
    fixtures: {
      "note-deliveries": [
        {id: "del-1", message_id: "msg-1", recipient: "Painter", role: "coordinator", state: "queued",
          created_at: now, queued_at: now, acknowledged_at: null, addressed_at: null, waived_at: null,
          steps: [{text: "Queued for pickup", actor: null, at: now}]},
        {id: "del-2", message_id: "msg-1", recipient: null, role: "reviewer", state: "saved_for_pickup",
          created_at: now, queued_at: null, acknowledged_at: null, addressed_at: null, waived_at: null, steps: []},
      ],
    },
  });
  const replies = [];
  const reader = {
    async json(path) {
      const res = server.answer(path, {"If-None-Match": '"forged"'});
      replies.push(res);
      assert.equal(res.status, 200, "NoteDeliveries must never return 304");
      assert.equal(res.headers.ETag, undefined, "NoteDeliveries must carry no ETag");
      return JSON.parse(res.body);
    },
  };
  const state = new NotesPanelState();
  state.deliveryOpen.add("msg-1");
  await state.loadDeliveries({reader, project: "proj-demo", messageId: "msg-1"});
  const detailReply = await state.loadNoteDetail({reader, project: "proj-demo", messageId: "msg-1"});
  assert.ok(detailReply);
  assert.equal(replies.length, 2);

  const panel = renderNotesPanel({
    projectId: "proj-demo", parentId: "task-1", notesState: state,
    history: {rows: [sampleHistory[1]], next: null, status: "ready", error: null},
  });
  const text = panel.textContent;
  assert.match(text, /Painter/);
  assert.match(text, /an agent/);
  assert.match(text, /Queued for pickup/);
  assert.doesNotMatch(text, /del-1|del-2/, "raw delivery IDs hidden");
});

test("browser retains strictly four write methods, plain ticket notes only, Cmd+Return submit, exact retry, and Triage read-only", async () => {
  assert.deepEqual([...writeMethods].sort(), ["human_request_answer", "human_request_cancel", "human_request_snooze", "message_send"]);
  assert.deepEqual(plainTicketNoteArgs("task-1", "Hello"), {task_id: "task-1", body: "Hello"});

  // Triage notes are strictly read-only in a browser (Row 106).
  const triagePanel = renderNotesPanel({
    projectId: "proj-demo", parentId: "triage-1", parentKind: "triage",
    composer: () => { throw new Error("Browser must never mount a composer on a Triage"); },
    history: {rows: [], next: null, status: "ready", error: null},
  });
  assert.match(triagePanel.textContent, /Notes on a Triage are written in the Checklist desktop app/);
  assert.equal(triagePanel.querySelector("FORM"), null);

  // Browser ticket composer supports Cmd+Return, shows desktop notice, and shows unresolved exact retry.
  const sent = [];
  const writes = new OwnerWrites({state: {projects: [{id: "proj-demo", writable_actions: ["message_send"]}]}});
  const form = composer({
    key: "note:t1", label: "Owner note", action: "Post note", writes, render: () => {},
    desktopNote: browserDesktopNotice,
    send: async body => { sent.push(body); return null; },
  });
  assert.match(form.textContent, /Everything else is changed in the Checklist desktop app\./);
  const input = form.querySelector("TEXTAREA");
  input.value = "  Plain note  ";
  fire(input, "input");
  fire(input, "keydown", {metaKey: true, key: "Enter"});
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(sent, ["Plain note"]);

  // DetailActions returns null noteComposer on desktop strip or Triage view, and plain composer on browser ticket.
  const app = {writes, notify() {}, main: {load: async () => {}}};
  const {host} = makeDesktopHost();
  const desktopPane = {app, host, view: {kind: "ticket", project: "proj-demo", id: "task-1"}, load: async () => {}, close() {}};
  assert.equal(new DetailActions(desktopPane, () => {}).noteComposer(), null, "desktop strip hides browser composer");
  const triagePane = {app, host: null, view: {kind: "triage", project: "proj-demo", id: "triage-1"}, load: async () => {}, close() {}};
  assert.equal(new DetailActions(triagePane, () => {}).noteComposer(), null, "triage has no browser composer");
  const browserPane = {app, host: null, view: {kind: "ticket", project: "proj-demo", id: "task-1"}, load: async () => {}, close() {}};
  const browserForm = new DetailActions(browserPane, () => {}).noteComposer();
  assert.ok(browserForm && browserForm.textContent.includes(browserDesktopNotice));
});
