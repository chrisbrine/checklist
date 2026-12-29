import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";

installDom();
const {purposeLabel, sections} = await import("./detail-view.js");
const {receivedNodes} = await import("./workspace-agents-received.js");

function textOf(node) {
  if (node == null) return "";
  if (typeof node === "string") return node;
  const own = node.textContent ?? "";
  if (own && (!node.children || node.children.length === 0)) return own;
  return (node.children ?? []).map(textOf).join(" ");
}

test("purposeLabel maps every Pass 32 structured message purpose", () => {
  assert.equal(purposeLabel("status_update"), "Status update");
  assert.equal(purposeLabel("question"), "Question");
  assert.equal(purposeLabel("blocker"), "Blocker");
  assert.equal(purposeLabel("handoff"), "Handoff");
  assert.equal(purposeLabel("dependency_ready"), "Dependency ready");
  assert.equal(purposeLabel("review_ready"), "Review ready");
  assert.equal(purposeLabel("decision"), "Decision");
  assert.equal(purposeLabel("action_required"), "Action required");
});

test("history rows render purpose, action_requested, reply state and non-authoritative agent provenance", () => {
  const historySection = sections.find(section => section.id === "history");
  const rows = historySection.rows([
    {
      id: "m1", project_id: "p1", task_id: "t1", kind: "message", event: "note",
      actor: "Worker A", origin: "agent", occurred_at: "2026-12-17T00:00:00Z",
      text_preview: "Proposed architecture choice", truncated: false, delivery_state: null,
      purpose: "decision", action_requested: "Confirm before merge",
      expected_response_state: "pending",
    },
    {
      id: "m2", project_id: "p1", task_id: "t1", kind: "message", event: "note",
      actor: "Worker B", origin: "agent", occurred_at: "2026-12-17T00:01:00Z",
      text_preview: "Plain legacy note", truncated: false, delivery_state: "saved_for_pickup",
    },
  ]);
  const firstText = textOf(rows[0]);
  assert.match(firstText, /Decision/);
  assert.match(firstText, /Confirm before merge/);
  assert.match(firstText, /Reply: pending/);
  assert.match(firstText, /Agent note \(non-authoritative\)/);

  const secondText = textOf(rows[1]);
  assert.match(secondText, /Plain legacy note/);
  assert.doesNotMatch(secondText, /non-authoritative/);
});

test("receivedNodes renders structured purpose, action_requested and expected_response_state", () => {
  const panel = {
    agent: {id: "s1", project_id: "p1", provider: "claude", lifecycle: "active", work: []},
    notes: {
      isRead: true,
      isLoading: false,
      error: null,
      next: null,
      rows: [{
        id: "r1", project_id: "p1", session_id: "s1", task_id: "t1", message_id: "m1",
        sender: "Orchestrator", origin: "agent", kind: "note", created_at: "2026-12-17T00:00:00Z",
        text_preview: "Blocked on schema migration", truncated: false,
        delivery_state: "queued", acknowledged_at: null,
        purpose: "blocker", action_requested: "Review column type",
        expected_response_state: "partially_answered",
      }],
    },
    texts: new Map(),
    page: {ports: {}},
    canChange: () => false,
    isOpen: () => false,
    toggle() {},
    toggleNote() {},
    moreNotes() {},
  };
  const rendered = textOf(receivedNodes(panel));
  assert.match(rendered, /Blocker/);
  assert.match(rendered, /Review column type/);
  assert.match(rendered, /Reply: partially answered/);
});
