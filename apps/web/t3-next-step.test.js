/* Shared next-step contract parity & mutation-fault tests (CL-864 T3). */
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {fileURLToPath} from "node:url";
import {nextStepRefreshAt, selectNextStep} from "./next-step.js";

const sharedFixturePath = fileURLToPath(new URL("../macos/Tests/Shared/next-step.json", import.meta.url));
const fixture = JSON.parse(readFileSync(sharedFixturePath, "utf8"));
const sampleNow = "2026-12-26T18:00:00Z";

test("selectNextStep matches every case in shared Tests/Shared/next-step.json", () => {
  assert.ok(fixture.cases.length >= 25);
  for (const item of fixture.cases) {
    const actual = selectNextStep(item.step, {
      statusName: item.status_name,
      statusReason: item.status_reason,
      now: item.now,
    });
    if (item.expected.kind === null) {
      assert.equal(actual, null, item.name);
    } else {
      assert.ok(actual, `${item.name}: expected a next step`);
      assert.deepEqual({
        kind: actual.kind,
        sentence: actual.sentence,
        button: actual.button,
        action: actual.action,
        target_id: actual.target_id,
      }, item.expected, item.name);
    }
  }
});

test("all four owner_requests cases on the exact same open Draft with brief behave per spec", () => {
  const base = {
    as_of: "2026-12-26T17:59:00Z",
    known: ["life", "canonical", "closed_as", "readiness", "has_brief"],
    life: "open", canonical: null, closed_as: null, readiness: "draft", has_brief: true,
  };
  assert.equal(selectNextStep({...base, owner_requests: null}), null, "missing right leaves owner_requests out -> null");
  assert.equal(selectNextStep({...base}), null, "failed read leaves owner_requests out -> null");
  const zero = selectNextStep({...base, known: ["owner_requests", ...base.known], owner_requests: "0"});
  assert.deepEqual([zero.kind, zero.sentence, zero.button, zero.action], ["draft_with_brief", "Not ready for pickup yet.", "Mark Ready", "ticket_change:status"]);
  const one = selectNextStep({...base, known: ["owner_requests", ...base.known], owner_requests: "1", first_request_id: "req-1"});
  assert.deepEqual([one.kind, one.sentence, one.button, one.action, one.target_id], ["owner_requests", "A question waits for you.", "Answer in Needs You", "open_request", "req-1"]);
});

test("omitting any reached input from known halts the walk with null, and older servers return null", () => {
  assert.equal(selectNextStep(null), null);
  assert.equal(selectNextStep(undefined), null);
  assert.equal(selectNextStep({as_of: sampleNow}), null);

  const full = {
    as_of: sampleNow,
    known: ["owner_requests", "life", "canonical", "closed_as", "readiness", "has_brief", "waits_for", "holder", "owner_can_start", "release_hold", "gates", "can_complete", "can_pick_up"],
    owner_requests: "0", life: "open", canonical: null, closed_as: null, readiness: "ready", has_brief: true,
    waits_for: null, holder: null, owner_can_start: false, release_hold: null,
    gates: {required: "0", open: "0", passed: "0", failed: "0"}, can_complete: false, can_pick_up: true,
  };
  assert.equal(selectNextStep(full).kind, "can_pick_up");
  for (const field of ["owner_requests", "life", "canonical", "closed_as", "readiness", "waits_for", "holder", "owner_can_start", "release_hold", "gates", "can_complete", "can_pick_up"]) {
    const trimmed = {...full, known: full.known.filter(k => k !== field)};
    assert.equal(selectNextStep(trimmed), null, `omitting ${field} must halt with null`);
  }
});

test("closed_as other uses statusName and never says Done; unnamed holder uses an agent; quiet clock flips strictly after quiet_after", () => {
  const closedOther = selectNextStep({
    as_of: sampleNow, known: ["owner_requests", "life", "canonical", "closed_as", "ended_at"],
    owner_requests: "0", life: "closed", canonical: null, closed_as: "other", ended_at: "2026-12-24T12:00:00Z",
  }, {statusName: "Won't fix", now: sampleNow});
  assert.equal(closedOther.kind, "closed_other");
  assert.equal(closedOther.button, null);
  assert.match(closedOther.sentence, /Won't fix on 24 December\./);
  assert.doesNotMatch(closedOther.sentence, /\bDone\b/);

  const workingStep = {
    as_of: sampleNow, known: ["owner_requests", "life", "canonical", "closed_as", "readiness", "has_brief", "waits_for", "holder"],
    owner_requests: "0", life: "open", canonical: null, closed_as: null, readiness: "ready", has_brief: true, waits_for: null,
    holder: {name: null, is_owner: false, phase: "active", last_sign_at: "2026-12-26T17:45:00Z", quiet_after: "2026-12-26T18:15:00Z", waiting: "build slot", progress: "Running checks"},
  };
  const atBoundary = selectNextStep(workingStep, {now: "2026-12-26T18:15:00Z"});
  assert.equal(atBoundary.kind, "holder_active");
  assert.match(atBoundary.sentence, /^an agent works on this\./);
  assert.equal(nextStepRefreshAt(workingStep, "2026-12-26T18:00:00Z"), Date.parse("2026-12-26T18:15:00Z"));

  const after = selectNextStep(workingStep, {now: "2026-12-26T18:25:00Z"});
  assert.equal(after.kind, "holder_quiet");
  assert.match(after.sentence, /No sign of an agent for 40 minutes\./);
  assert.equal(after.action, "work_form:check_stopped");
});

test("failing-rule mutation proofs: wrong precedence or unknown-as-zero faults must fail shared fixture", () => {
  const unknownDraft = fixture.cases.find(c => c.name === "draft_four_cases_1_missing_right");
  const mutated = {...unknownDraft.step, known: ["owner_requests", ...unknownDraft.step.known], owner_requests: "0"};
  assert.notEqual(selectNextStep(mutated, {now: unknownDraft.now})?.kind ?? null, unknownDraft.expected.kind, "Treating unknown owner_requests as 0 must diverge");

  const missingGates = fixture.cases.find(c => c.name === "unknown_stops_at_gates");
  const mutatedGates = {...missingGates.step, known: ["gates", ...missingGates.step.known], gates: {required: "0", open: "0", passed: "0", failed: "0"}};
  assert.notEqual(selectNextStep(mutatedGates, {now: missingGates.now})?.kind ?? null, missingGates.expected.kind, "Treating missing gates as passed must diverge");

  const canceledCase = fixture.cases.find(c => c.name === "line_06_closed_canceled_with_reason");
  const mutatedCancel = {...canceledCase.step, closed_as: "done"};
  assert.notEqual(selectNextStep(mutatedCancel, {now: canceledCase.now})?.kind ?? null, canceledCase.expected.kind, "Treating canceled as done must diverge");
});

test("strips bidi direction controls from canceled and fallback reasons in displayed Next Step text (F09)", async () => {
  const {installDom} = await import("./testing/fake-dom.js");
  installDom();
  const {renderTicketDetail} = await import("./detail-ticket.js");
  const bidiReason = "Superseded \u202Egnilr\u2066 by CL-916\u2069.";
  const canceledStep = {
    as_of: sampleNow, known: ["owner_requests", "life", "canonical", "closed_as", "ended_at"],
    owner_requests: "0", life: "closed", canonical: null, closed_as: "canceled", ended_at: "2026-12-25T10:00:00Z",
  };
  const detail = {
    summary: {id: "t-bidi", project_id: "p", key: "CL-920", title: "Canceled", status_name: "Canceled", status_category: "canceled", revision: "1"},
    status_reason: {text: bidiReason, actor: "Owner", at: "2026-12-25T10:00:00Z"},
    step: canceledStep,
  };
  const nodes = renderTicketDetail(detail, {now: sampleNow});
  const nextStepEl = nodes.find(n => n.classes?.has("detail-next-step"));
  const displayed = nextStepEl.querySelectorAll("P").find(p => p.classes?.has("next-step-text")).textContent;
  assert.doesNotMatch(displayed, /[\u202A-\u202E\u2066-\u2069\0]/, "canceled .next-step-text must strip bidi controls");
  assert.match(displayed, /Superseded gnilr by CL-916\./);

  const fallbackStep = selectNextStep({
    as_of: sampleNow,
    known: ["owner_requests", "life", "canonical", "closed_as", "readiness", "has_brief", "waits_for", "holder", "owner_can_start", "release_hold", "gates", "can_complete", "can_pick_up"],
    owner_requests: "0", life: "open", canonical: null, closed_as: null, readiness: "ready", has_brief: true,
    waits_for: null, holder: null, owner_can_start: false, release_hold: null,
    gates: {required: "0", open: "0", passed: "0", failed: "0"}, can_complete: false, can_pick_up: false,
  }, {statusName: "Parked\u202E", statusReason: `Wait\u202Ereason`, now: sampleNow});
  assert.doesNotMatch(fallbackStep.sentence, /[\u202A-\u202E\u2066-\u2069\0]/, "fallback status/reason must strip bidi controls");
  assert.equal(fallbackStep.sentence, "Waitreason");
});
