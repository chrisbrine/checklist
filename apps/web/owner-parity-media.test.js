import assert from "node:assert/strict";
import {test} from "node:test";
import {fill, openPage, press, skip, submit} from "./testing/owner-browser.js";
import {chunkId, entry, reserved, row} from "./testing/owner-media-fixture.js";

async function waitFor(tab, label) {
  await tab.until(label, text => {
    const form = document.querySelector("dialog form");
    return form?.getAttribute("aria-label") === text && !form.querySelector("fieldset").disabled;
  }, label);
}

async function review(tab, action) {
  await press(tab, "Decide selected item");
  await press(tab, action);
  await waitFor(tab, action);
}

async function record(tab, sent) {
  await review(tab, "Record decision");
  assert.deepEqual(await tab.run(() => {
    const form = document.querySelector("dialog form");
    return [form.elements.disposition.value, form.elements.winner_id.value, form.querySelectorAll("pre").length];
  }), ["", "", 2]);
  await fill(tab, {disposition: "accepted", winner_id: "second"});
  assert.equal(sent.length, 0);
  await fill(tab, {inspected: true, winner_id: ""});
  await tab.until("winner refusal", () => document.querySelector("dialog [role=alert]")?.innerText.includes("winning take"));
  assert.equal(sent.length, 0);
  await submit(tab, {winner_id: "second"});
  assert.equal(sent[0].args.winner_id, "second");
  assert.deepEqual(sent[0].args.items, [entry]);
  await review(tab, "Adopt suggestion");
  await submit(tab, {suggestion_id: "s", winner_id: "second", inspected: true});
  assert.equal(sent[1].args.suggestion_id, "s");
}

async function preview(tab, name, fields, confirm, inspect) {
  await press(tab, "Manage rounds");
  await press(tab, name);
  if (fields) {
    await waitFor(tab, name);
    await fill(tab, fields);
  }
  await waitFor(tab, confirm);
  if (inspect) inspect(await tab.run(() => document.querySelector("dialog form").innerText));
  await submit(tab, {});
}

async function links(tab, sent) {
  for (const task_id of ["ticket", null]) {
    await review(tab, "Link or unlink item");
    await fill(tab, {task_id: task_id ?? ""});
    await waitFor(tab, "Update ticket link");
    await submit(tab, {});
    assert.deepEqual(sent.at(-1).args, {round_id: row.round_id, expected_revision: 1, item_id: row.id, task_id});
  }
}

async function selection(tab, name, fields) {
  await press(tab, "Manage rounds");
  await press(tab, name);
  await waitFor(tab, "Preview " + name.toLowerCase());
  await fill(tab, {...fields, ["include:" + row.id]: true});
}

async function group(tab, sent) {
  await selection(tab, "Group decisions", {disposition: "accepted"});
  await waitFor(tab, "Apply group decision");
  await submit(tab, {winner0: "second", inspected: true});
  assert.equal(sent.at(-2).args.items[0].winner_id, "second");
  assert.equal(sent.at(-1).args.chunk_id, chunkId);
  assert.equal(sent.at(-1).command_id, reserved);
}

async function rounds(tab, sent) {
  await selection(tab, "Rework", {epic_id: "epic"});
  await waitFor(tab, "Create rework tickets");
  await submit(tab, {});
  assert.equal(sent.at(-1).args.preview_digest, "digest");
  await selection(tab, "Follow-up round", {title: "Next review", ["carry:" + row.id]: true});
  await waitFor(tab, "Create follow-up round");
  await submit(tab, {});
  assert.deepEqual(sent.at(-1).args.items, [{item_id: row.id, carry_decision_id: "decision"}]);
}

async function contexts(tab, media, sent) {
  await preview(tab, "New direction", {body: "Focus on the tail"}, "Approve direction");
  media.round.project_context_approval_required = true;
  media.round.project_context_approval = {id: "context", project_id: row.project_id, project_revision: 5,
    sha256: "f".repeat(64), body: "Current project context"};
  await preview(tab, "Review project context", null, "Approve this context");
  assert.equal(sent.at(-1).args.expected_project_revision, 5);
  Object.assign(media.round, {attention_ids: ["attention-42"], context_attention: true,
    attention: [{id: "attention-42", source_id: "source-52"}],
    attention_sources: [{id: "source-52", body: "Keep both ears visible throughout the turn."}]});
  await preview(tab, "Reconcile context", {action: "migrate", reason: "Use updates"}, "Confirm context change", text => {
    assert.match(text, /Keep both ears visible throughout the turn\./);
    assert.doesNotMatch(text, /attention-42|source-52/);
  });
  assert.deepEqual(sent.at(-1).args.attention_ids, ["attention-42"]);
}

for (const chrome of [undefined, "app"]) {
  test("Chromium verifies evidence, decisions, links and round previews on " + (chrome ?? "web"), {skip}, async t => {
    const {tab, sent, media} = await openPage(t, "media", chrome);
    await record(tab, sent);
    await links(tab, sent);
    await group(tab, sent);
    await rounds(tab, sent);
    await contexts(tab, media, sent);
    assert.deepEqual(sent.map(command => command.url.split("/").at(-1)), ["media_decide", "media_adopt_suggestion",
      "media_item_link_task", "media_item_link_task", "media_bulk_prepare", "media_bulk_apply", "media_rework_create",
      "media_round_successor", "media_context_approve", "media_context_approve", "media_context_reconcile"]);
    assert.deepEqual(tab.problems, []);
  });

  test("Chromium refuses changed evidence on " + (chrome ?? "web"), {skip}, async t => {
    const {tab, sent, media} = await openPage(t, "media", chrome);
    await review(tab, "Record decision");
    media.item.target.candidate_ids.reverse();
    media.item.candidates.reverse();
    await fill(tab, {disposition: "accepted", winner_id: "second", inspected: true});
    await tab.until("stale review", () => document.querySelector("dialog [role=alert]")?.innerText.includes("review changed"));
    assert.equal(sent.length, 0);
  });
}
