import assert from "node:assert/strict";
import {test} from "node:test";
import {fill, openPage, press, project, skip, submit} from "./testing/owner-browser.js";

async function change({tab, sent}, panel, label, values, receipt = false) {
  const count = sent.length;
  await press(tab, "Settings");
  await press(tab, panel);
  await press(tab, label);
  if (receipt) {
    await fill(tab, values);
    await tab.until("inspect receipt", () => document.querySelector("dialog .owner-result")?.textContent.includes("created"));
    await press(tab, "Close");
  } else await submit(tab, values);
  assert.equal(sent.length, count + 1);
  assert.deepEqual(tab.problems, []);
  return sent[count];
}

const settings = "Project settings";
const types = "Review types and intake";
const storage = "Storage and backups";

test("Chromium edits project symbol and accent, clears imported art and sends capture defaults and work health", {skip}, async t => {
  const session = await openPage(t, "tickets");
  const defaults = {kind: "bug", priority: "high"};
  const art = {name: "North", key_prefix: "NO", icon: "star", accent: "#ff2200"};
  const edit = await change(session, settings, "Edit project", {...art, capture_defaults: JSON.stringify(defaults)});
  assert.equal(edit.project_id, project);
  assert.deepEqual(edit.args, {...art, expected_revision: 3, capture_defaults: defaults});
  const clear = await change(session, settings, "Clear icon", {});
  assert.match(clear.url, /project_icon_clear$/);
  assert.deepEqual(clear.args, {expected_revision: 3});
  const health = {inactive_minutes: 30};
  const saved = await change(session, settings, "Save settings", {work_health_settings: JSON.stringify(health)});
  assert.deepEqual(saved.args.work_health_settings, health);
  assert.equal(saved.args.expected_revision, 3);
});

for (const kind of ["tag", "status"]) {
  test("Chromium creates, renames, reorders and retires a project " + kind, {skip}, async t => {
    const session = await openPage(t, "tickets");
    const options = {name: "Hold", color: "#562256", sort_order: 4};
    const fields = kind === "tag" ? options : {...options, category: "queued"};
    const id = {[kind + "_id"]: "original", expected_revision: 7};
    const move = kind === "tag" ? {} : {remap_target_status_id: "other", expected_task_revisions: '{"one":5}'};
    const create = await change(session, settings, "New " + kind, fields);
    assert.deepEqual(create.args, fields);
    const update = {...id, name: "Recheck", color: "#102030", sort_order: 2};
    const edit = await change(session, settings, "Edit " + kind, update);
    assert.deepEqual(edit.args, update);
    const retire = await change(session, settings, "Retire " + kind, {...id, ...move});
    assert.deepEqual(retire.args, kind === "tag" ? id : {...id, remap_target_status_id: "other", expected_task_revisions: {one: 5}});
    for (const [index, action] of ["create", "edit", "retire"].entries()) {
      assert.equal(session.sent[index].url, "/v1/commands/" + kind + "_" + action);
      assert.equal(session.sent[index].project_id, project);
    }
  });
}

test("Chromium previews policy, keeps provider routing and review gates, and binds application to proposal digest", {skip}, async t => {
  const session = await openPage(t, "tickets");
  const policy = {providers: ["gemini"], routing: {worker: "gemini"}, review_required: true, owner_approval: true};
  const propose = await change(session, settings, "Propose policy", {expected_revision: 3, policy: JSON.stringify(policy)}, true);
  assert.deepEqual(propose.args, {expected_revision: 3, policy});
  const approval = {expected_revision: 3, proposal_id: "proposal", digest: "a".repeat(64), reason: "Reviewed"};
  const apply = await change(session, settings, "Apply policy", approval);
  assert.match(apply.url, /policy_apply$/);
  assert.deepEqual(apply.args, approval);
});

test("Chromium binds missing storage settlements and retention changes to exact records", {skip}, async t => {
  const session = await openPage(t, "tickets");
  const missing = {family: "attachment", record_id: "rec", relative_path: "evidence/photo.png"};
  const settle = await change(session, storage, "Confirm missing storage item", missing);
  assert.deepEqual(settle.args, missing);
  assert.equal(settle.project_id, project);
  const save = await change(session, storage, "Save backup retention", {backup_keep_count: 11});
  assert.deepEqual(save.args, {backup_keep_count: 11});
  assert.equal(save.project_id, undefined);
  const answer = {request_id: "req", response_id: "resp"};
  assert.deepEqual((await change(session, storage, "Apply retention answer", answer)).args, answer);
});

test("Chromium creates, revises, adopts, enables, retires and restores review types", {skip}, async t => {
  const session = await openPage(t, "tickets");
  const id = {type_id: "type", expected_revision: 8};
  for (const [label, method, values] of [
    ["New review type", "create", {title: "Model sheets", rubric: "Clarity"}],
    ["Edit review type", "revise", {...id, title: "Updated"}],
    ["Adopt type revision", "adopt", {...id, type_revision_id: "rev", observed_type_token: "exact"}],
    ["Enable starter", "adopt_starter", {expected_revision: 8, starter: "stills"}],
    ["Retire type", "retire", id], ["Restore type", "restore", id],
  ]) {
    const cmd = await change(session, types, label, values);
    assert.equal(cmd.url, "/v1/commands/media_type_" + method);
    assert.deepEqual(cmd.args, values);
  }
});

test("Chromium creates a Draft round, adds an item and requires the selected revision and reason for deletion", {skip}, async t => {
  const session = await openPage(t, "tickets");
  for (const [label, method, values] of [
    ["New round", "media_round_create", {title: "Options", type_id: "art", task_id: "ticket"}],
    ["Add item", "media_item_create", {round_id: "r", title: "Left"}],
    ["Delete round", "media_round_delete", {round_id: "r", expected_revision: 7, reason: "Duplicate"}],
  ]) {
    const cmd = await change(session, "Media rounds", label, values);
    assert.equal(cmd.url, "/v1/commands/" + method);
    assert.deepEqual(cmd.args, values);
  }
});

test("Chromium shows the winning and local draft and resolves only the displayed generation", {skip}, async t => {
  const {tab} = await openPage(t, "tickets");
  const choice = await tab.run(async () => {
    const {draftEvents, draftWarning, draftStorageBusy} = await import("./owner-drafts.js");
    const key = ["project", "request", "1", "field"];
    const snapshot = {text: "Winning A", alternatives: {other: "Draft B"}, draftVersion: "6", generation: "2"};
    const calls = [];
    window.checklistDrafts = {
      read: async () => ({text: "Original", draftVersion: "5"}),
      set: async (_, text, expected) => {
        calls.push(["save", text, expected]);
        if (expected === "5") throw Object.assign(new Error(), {conflict: snapshot});
        return {draftVersion: "8"};
      },
      resolve: async (_, text, version) => {
        calls.push(["choose", text, version]);
        return {text, draftVersion: "7"};
      },
    };
    const field = document.createElement("textarea");
    field.dataset.draftKey = JSON.stringify(key);
    const warning = draftWarning(key);
    document.body.append(field, warning);
    const events = draftEvents(key, () => field.value, text => { field.value = text; });
    field.addEventListener("input", events.input);
    await events.focus({currentTarget: field});
    const restored = field.value;
    field.value = "Draft B";
    await events.input({currentTarget: field});
    const texts = [...warning.querySelectorAll("pre")].map(node => node.textContent);
    warning.querySelector("button").click();
    await new Promise(resolve => setTimeout(resolve, 0));
    return {restored, texts, value: field.value, calls, clear: warning.hidden && !draftStorageBusy()};
  });
  assert.equal(choice.restored, "Original");
  assert.deepEqual(choice.texts, ["Winning A", "Draft B"]);
  assert.equal(choice.value, "Winning A");
  assert.deepEqual(choice.calls[0], ["save", "Draft B", "5"]);
  assert.equal(choice.calls[1][2].generation, "2");
  assert.equal(choice.calls.length, 2, "resolution does not trigger a second save");
  assert.equal(choice.clear, true);
});

test("Chromium dismisses only current suggestions and withdraws only the selected published decision", {skip}, async t => {
  const {tab, sent} = await openPage(t, "media", "app");
  await press(tab, "Decide selected item");
  await press(tab, "Dismiss suggestion");
  await fill(tab, {suggestion_id: "old"});
  await tab.until("changed advice", () => document.querySelector("dialog [role=alert]")?.innerText.includes("review changed"));
  assert.equal(sent.length, 0);
  await submit(tab, {suggestion_id: "s"});
  assert.match(sent[0].url, /media_suggestion_dismiss$/);
  assert.deepEqual(sent[0].args, {round_id: "r-1", suggestion_id: "s"});
  await press(tab, "Decide selected item");
  await press(tab, "Withdraw decision");
  await submit(tab, {});
  assert.match(sent[1].url, /media_decision_withdraw$/);
  assert.equal(sent[1].args.items[0].target_id, "t-i1");
  assert.equal(sent[1].args.manifest_id, "published");
  assert.equal(sent.length, 2);
});
