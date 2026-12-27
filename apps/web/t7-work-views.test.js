/* Unit, contract, limitation and claim-credential canary tests for CL-864 T7 Work web modules (rows 139-156). */
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";

installDom();
const {detailSegments} = await import("./detail-segments.js");
const {TicketHost, buildTicketIntent} = await import("./ticket-intents.js");
const {TicketTestServer, defaultProject} = await import("./testing/ticket-server.js");
const {evaluateHealthClock} = await import("./attempts-view.js");
const {describeConversation, providerLabel, scrubWorkPayload, secretFieldNames} = await import("./conversations-view.js");
const {WorkPanelLoader, containsWorkSecret, renderWorkPanel} = await import("./detail-work.js");

const canaryToken = "deadbeef0123456789abcdef0123456789abcdef0123456789abcdefdeadbeef";
const canaryCursor = "dir-secret-canary-9876543210";
const shaA = "1".repeat(64);
const handle = "0123456789abcdef0123456789abcdef";
const now = "2026-12-26T18:45:00Z";

function makeDesktopHost(calls) {
  const scope = {
    document: {documentElement: {dataset: {}, style: {setProperty() {}}}},
    dispatchEvent() {},
    __checklistHost: {
      version: 1,
      capabilities: ["work_form", "review_form", "handoff_form", "source_lookup", "hand_out", "native_sheet", "open_request"],
      request: async (kind, payload) => { calls.push([kind, payload]); return {ok: true}; },
    },
  };
  return new TicketHost(scope);
}

function sampleDetailAndHealth(ownerHeld, phase) {
  return {
    detail: {
      summary: {id: "task-1", project_id: defaultProject, key: "CL-101", title: "Work test", revision: "5", status_category: "active"},
      pending_rules: "10",
      requirements: {checks: ["Verify contrast >= 4.5:1"], reject_bar: "Any overflow rejects.", required_evidence: ["test", "installed"]},
      step: {
        as_of: now, known: ["owner_requests", "holder", "owner_can_start", "can_complete"],
        owner_requests: "0", first_request_id: "req-1",
        holder: {name: ownerHeld ? "Owner" : "Painter", is_owner: ownerHeld, phase, quiet_after: "2026-12-26T18:30:00Z"},
        owner_can_start: !ownerHeld, release_hold: null, can_complete: !ownerHeld,
      },
    },
    health: {
      task_id: "task-1", project_id: defaultProject,
      warnings: [{text: "Wait approaching deadline", actor: null, at: "2026-12-26T18:00:00Z"}],
      wait: {text: "Waiting for capture window", actor: "Painter", at: "2026-12-26T17:40:00Z"},
      wait_due_at: "2026-12-26T18:15:00Z", check_open: false, last_sign_at: "2026-12-26T17:45:00Z", quiet_after: "2026-12-26T18:30:00Z",
      conversations: [
        {label: "Painter", provider: "claude", role: "implementer", lifecycle: "active", observation: "observed", claim_token: canaryToken},
        {label: "Scout", provider: "gemini", role: "reviewer", lifecycle: "ended", observation: "unknown"},
        {label: null, provider: "codex", role: "reviewer", lifecycle: "ended", observation: "confirmed_closed"},
        {label: "Drifter", provider: "gemini", role: "implementer", lifecycle: "quiet", observation: "unknown"},
      ],
    },
  };
}

function sampleAttemptsAndSub(ownerHeld, phase) {
  const rows = [
    {id: "sub-1", is_current: true, kind: "files", author: "Painter", created_at: "2026-12-26T17:30:00Z", file_count: "2", check_count: "1", has_playtest: true},
    {id: "sub-0", is_current: false, kind: "decision", author: "Owner", created_at: "2026-12-26T16:00:00Z", file_count: "0", check_count: "0", has_playtest: false},
  ];
  return {
    attempts: {rows: [
      {id: "att-1", phase, state: "active", holder: ownerHeld ? "Owner" : "Painter", provider: "gemini",
        is_owner: ownerHeld, is_current: true, waiting: "capture window", checkpoint: "Halfway done",
        started_at: "2026-12-26T16:15:00Z", claim_token: canaryToken, direction_cursor: canaryCursor},
      {id: "att-0", phase: "implementation", state: "released", holder: "OldWorker", provider: "codex",
        is_owner: false, is_current: false, outcome: "released", ended_at: "2026-12-26T15:00:00Z"},
    ]},
    submissions: {rows},
    submission: {
      summary: rows[0], decision: {text: "Verified layout bundle", actor: "Painter", at: "2026-12-26T17:30:00Z"},
      files: [{attachment_id: "att-file-1", name: "results.xml", version: "1", sha256: shaA, availability: "available", role: "log", claim_token: canaryToken}],
      checks: [{name: "layout-320px", result: "passed", detail: "0 px overflow"}],
      measures: [{name: "frame_p95", unit: "ms", before: "12.5", after: "8.4", limit: "16.6"}],
      playtest: {scenario: "Scroll 1,500 rows", build: "b-1", version: "1.0", platform: "WebKit", files: []},
      sources: [{id: "src-1", submission_id: "sub-1", state: "completed", kind: "git_capture", result: "clean", facts: [{name: "Commit", value: "abc12345"}]}],
      facts: [{name: "Manifest ID", value: "sub-1"}, {name: "SHA-256", value: shaA}],
    },
  };
}

function sampleReviewAndSources() {
  return {
    review: {rows: [
      {kind: "gate", id: "gate-1", project_id: defaultProject, task_id: "task-1", gate: "review", state: "queued",
        verdict: null, reviewer: null, manifest_id: "sub-1", sha256: shaA, is_current: true},
      {kind: "gate", id: "gate-2", project_id: defaultProject, task_id: "task-1", gate: "security", state: "blocked",
        verdict: "reject", verdict_id: "verd-99", reviewer: "Auditor", rationale: "Fix narrow row.", report: "Checked WebKit.",
        manifest_id: "sub-1", sha256: shaA, is_current: true},
      {kind: "finding", id: "find-1", project_id: defaultProject, task_id: "task-1", request_id: "gate-2",
        parent_gate: {id: "gate-2", project_id: defaultProject, task_id: "task-1", gate: "security", manifest_id: "sub-1", sha256: shaA},
        severity: "high", disposition: "open", text: "Narrow row badge wraps."},
      {kind: "gate", id: "gate-human", project_id: defaultProject, task_id: "task-1", gate: "human_approval", state: "queued",
        verdict: null, manifest_id: "sub-1", sha256: shaA, is_current: true},
    ]},
    sources: {rows: [{id: "src-standalone", submission_id: null, state: "completed", kind: "check_run", result: "passed", facts: [{name: "Suite", value: "smoke"}]}]},
  };
}

function sampleState({ownerActive = false, ownerReview = false} = {}) {
  const ownerHeld = ownerActive || ownerReview;
  const phase = ownerReview ? "review" : "implementation";
  return {...sampleDetailAndHealth(ownerHeld, phase), ...sampleAttemptsAndSub(ownerHeld, phase), ...sampleReviewAndSources()};
}

function collectText(node) {
  let out = node?.textContent ?? "";
  for (const child of node?.childNodes ?? []) out += " " + collectText(child);
  return out;
}

function clickKey(root, key) {
  const btn = root.querySelectorAll("button").find(b => b.dataset?.key === key);
  assert.ok(btn, `Expected button with data-key=${key}`);
  btn.listeners.get("click")[0]({currentTarget: btn});
}

test("detail-work registers ticket:work segment and guards all claim credential canaries", () => {
  assert.equal(detailSegments.has("ticket", "work"), true);
  const scrubbed = scrubWorkPayload({
    ok: "safe", claim_token: canaryToken, direction_cursor: canaryCursor,
    nested: {attempt_token: canaryToken, session_token: "tok", host_path: "/Users/secret"},
  });
  assert.equal(containsWorkSecret(scrubbed, [canaryToken, canaryCursor]), false);
  assert.equal(containsWorkSecret({claim_token: canaryToken}, [canaryToken]), true);

  const panel = detailSegments.get("ticket", "work")({...sampleState({ownerActive: true}), now});
  const text = collectText(panel);
  assert.equal(text.includes(canaryToken), false, "claim_token canary must never enter DOM");
  assert.equal(text.includes(canaryCursor), false, "direction_cursor canary must never enter DOM");
  assert.equal(text.includes(shaA), false, "SHA-256 must stay hidden when Verification info is collapsed");
});

test("rows 147 & 153 limitations preserved, Start/Open in T3 hidden, and closed conversations require host proof", () => {
  const calls = [];
  const host = makeDesktopHost(calls);
  const panel = renderWorkPanel({...sampleState({ownerActive: true}), host, now, canCodexDraft: true});
  const text = collectText(panel);

  assert.match(text, /Set for the project and this kind of ticket\./);
  assert.doesNotMatch(text, /Override requirements|Save ticket requirements/i);
  assert.match(text, /Independent verdicts are recorded by an eligible reviewer\./);
  assert.doesNotMatch(text, /Record verdict|Submit verdict|Approve gate/i);
  assert.doesNotMatch(text, /Start in T3|Open in T3/i);
  assert.equal(providerLabel("gemini"), "Gemini");
  assert.match(text, /Gemini/);
  assert.match(text, /Codex, Claude, or Gemini/);
  assert.equal(describeConversation({lifecycle: "ended", observation: "confirmed_closed"}).status, "Closed (proved)");
  assert.equal(describeConversation({lifecycle: "ended", observation: "unknown"}).status, "Closure unproved");
  assert.equal(describeConversation({lifecycle: "quiet", observation: "unknown"}).status, "Quiet");
  assert.match(text, /Closure unproved/);
  assert.match(text, /Closed \(proved\)/);
  assert.match(text, /Silence never proves closure/);
  const clock = evaluateHealthClock({quiet_after: "2026-12-26T18:30:00Z", wait_due_at: "2026-12-26T18:15:00Z"}, {now, holderName: "Painter"});
  assert.deepEqual([clock.quiet, clock.waitPast], [true, true]);
  assert.match(clock.quietNotice, /Silence never frees a claim/);
});

test("desktop intents validate cleanly against T0 ticket-intents contract and browser renders zero dead buttons", async () => {
  const calls = [];
  const host = makeDesktopHost(calls);
  const expanded = new Set(["work:all-sources"]);
  const panel = renderWorkPanel({
    ...sampleState({ownerActive: true}),
    host, now, expanded, canCodexDraft: true,
    handles: {files: new Map([["att-file-1", handle]])},
  });
  for (const key of [
    "work:checkpoint", "work:submit", "work:decision", "work:release", "work:recover_claim",
    "work:acknowledge", "work:complete", "work:check_stopped", "work:file:att-file-1", "work:source_lookup",
    "work:requirements:settings", "work:inspect-gate:gate-1", "work:prepare:gate-1", "work:retry:gate-2",
    "work:waive:find-1", "work:owner-verify:gate-human", "work:handoff:manual", "work:handoff:codex",
    "work:handoff:access", "work:handoff:settings",
  ]) {
    clickKey(panel, key);
  }
  await new Promise(resolve => setTimeout(resolve, 10));
  assert.equal(calls.length, 20);
  for (const [kind, payload] of calls) {
    assert.ok(buildTicketIntent(kind, payload), `Validated intent ${kind}`);
    assert.equal(containsWorkSecret(payload, [canaryToken, canaryCursor]), false);
  }
  const startCalls = [];
  const startHost = makeDesktopHost(startCalls);
  const startPanel = renderWorkPanel({...sampleState({ownerActive: false}), host: startHost, now});
  clickKey(startPanel, "work:start");
  await new Promise(resolve => setTimeout(resolve, 10));
  assert.deepEqual(startCalls[0], ["work_form", {project_id: defaultProject, task_id: "task-1", revision: "5", form: "start"}]);
  assert.ok(buildTicketIntent(...startCalls[0]));
  const reviewCalls = [];
  const reviewHost = makeDesktopHost(reviewCalls);
  const reviewPanel = renderWorkPanel({...sampleState({ownerReview: true}), host: reviewHost, now});
  clickKey(reviewPanel, "work:release-review:gate-1");
  await new Promise(resolve => setTimeout(resolve, 10));
  assert.deepEqual(reviewCalls[0], ["review_form", {project_id: defaultProject, task_id: "task-1", form: "release", request_id: "gate-1"}]);

  const browserPanel = renderWorkPanel({...sampleState({ownerActive: true}), host: null, now});
  const browserButtons = browserPanel.querySelectorAll("button").map(b => b.dataset?.key);
  for (const forbidden of ["work:start", "work:checkpoint", "work:submit", "work:waive:find-1", "work:handoff:manual"]) {
    assert.equal(browserButtons.includes(forbidden), false, `Browser must not render ${forbidden}`);
  }
  assert.match(collectText(browserPanel), /Everything else is changed in the Checklist desktop app\./);
});

test("WorkPanelLoader reads T0/T8 routes via TicketTestServer and tolerates older servers returning 404", async () => {
  const server = new TicketTestServer();
  const reader = {
    async json(path) {
      const res = server.answer(path);
      if (res.status !== 200) {
        const err = new Error(`HTTP ${res.status}`);
        err.status = res.status;
        throw err;
      }
      return JSON.parse(res.body);
    },
  };
  const loader = new WorkPanelLoader(reader);
  const loaded = await loader.load(defaultProject, "task-1");
  assert.ok(loaded.health);
  assert.ok(loaded.submissions.rows.length >= 1);
  assert.ok(loaded.submission);
  assert.ok(loaded.sources.rows.some(r => r.submission_id === null), "Standalone source run loaded");

  server.oldServer = true;
  const degraded = await loader.load(defaultProject, "task-1");
  assert.equal(degraded.health, null);
  assert.deepEqual(degraded.submissions.rows, []);
  assert.equal(degraded.submission, null);
  assert.deepEqual(degraded.sources.rows, []);
});

test("shared work-cases.json parity aligns forbidden fields, providers, hidden T3 controls and review_form targets", () => {
  const fixture = JSON.parse(readFileSync(new URL("../macos/Tests/Shared/work-cases.json", import.meta.url), "utf8"));
  assert.deepEqual([...secretFieldNames].sort(), [...fixture.forbidden_secret_fields].sort());
  assert.deepEqual(fixture.supported_providers, ["codex", "claude", "gemini"]);
  assert.deepEqual(fixture.supported_providers.map(providerLabel), ["Codex", "Claude", "Gemini"]);
  for (const item of fixture.cases) {
    const base = {project_id: defaultProject, task_id: "task-1", form: item.form};
    if (item.intent_kind === "work_form") base.revision = "5";
    if (item.intent_kind === "review_form") base[item.form === "waive" ? "finding_id" : "request_id"] = "target-1";
    assert.ok(buildTicketIntent(item.intent_kind, base), `work-cases.json parity: ${item.name}`);
  }
  assert.ok(buildTicketIntent("review_form", {project_id: defaultProject, task_id: "task-1", form: "waive", target_id: "find-1"}));
  assert.throws(() => buildTicketIntent("review_form", {
    project_id: defaultProject, task_id: "task-1", form: "waive", finding_id: "f1", request_id: "r1",
  }));
});
