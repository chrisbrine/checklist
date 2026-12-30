import assert from "node:assert/strict";
import {test} from "node:test";
import {projectSelector} from "./routes.js";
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
    const {tab, sent} = await openPage(t, "tickets");
    const taxonomyPath = "/v1/projects/" + projectSelector(project) + "/taxonomy";
    const label = kind === "tag" ? "OrigTag" : "OrigStatus";
    const statusRow = {id: "original", name: "OrigStatus", project_id: project, revision: "7", category: "queued"};
    const tagRow = {id: "original", name: "OrigTag", project_id: project, revision: "7"};
    await tab.run((path, sRow, tRow) => {
      const next = window.fetch;
      window.fetch = (url, init) => url === path ? Promise.resolve(Response.json({data: {item: {
        project_id: sRow.project_id, statuses: [sRow, {...sRow, id: "other", name: "Other"}], tags: [tRow],
      }}})) : next(url, init);
    }, taxonomyPath, statusRow, tagRow);
    const options = {name: "Hold", color: "#562256", sort_order: 4};
    const fields = kind === "tag" ? options : {...options, category: "queued"};
    const id = {[kind + "_id"]: "original", expected_revision: 7};
    const move = kind === "tag" ? {} : {remap_target_status_id: "other", expected_task_revisions: '{"one":5}'};
    await press(tab, "Settings");
    await press(tab, settings);
    await press(tab, "Statuses and tags");
    await press(tab, "New " + kind);
    await submit(tab, fields);
    assert.deepEqual(sent[0].args, fields);
    await press(tab, "Settings");
    await press(tab, settings);
    await press(tab, "Statuses and tags");
    await press(tab, "Edit " + label);
    const update = {name: "Recheck", color: "#102030", sort_order: 2};
    await fill(tab, update);
    await tab.until("saved edit", text => document.querySelector("dialog[open]")?.innerText.includes(text), "Saved " + kind + ".");
    assert.deepEqual(sent[1].args, kind === "tag" ? {...id, ...update} : {...id, ...update, category: "queued"});
    await press(tab, "Reload");
    await press(tab, "Retire " + label);
    await fill(tab, move);
    await tab.until("saved retire", text => document.querySelector("dialog[open]")?.innerText.includes(text), "Saved " + kind + ".");
    await press(tab, "Close");
    assert.deepEqual(sent[2].args, kind === "tag" ? id : {...id, remap_target_status_id: "other", expected_task_revisions: {one: 5}});
    for (const [index, action] of ["create", "edit", "retire"].entries()) {
      assert.equal(sent[index].url, "/v1/commands/" + kind + "_" + action);
      assert.equal(sent[index].project_id, project);
    }
    assert.deepEqual(tab.problems, []);
  });
}

test("Chromium previews policy, keeps provider routing and review gates, and binds application to proposal digest", {skip}, async t => {
  const {tab, sent, media} = await openPage(t, "tickets");
  const digest = "a".repeat(64);
  const currentPolicy = {
    routing_preset: "shared", allowed_providers: ["codex", "claude", "gemini"],
    roles: Object.fromEntries(["coordinator", "implementer", "reviewer"].map(role => [role, {providers: ["gemini"]}])),
    required_gates: ["review"], review_batch_policy: "complete_passing_independently", task_kind_overrides: [], lane_capacities: {},
  };
  media.readOwner = method => method === "policy_get" ? {revision: 5, policy: currentPolicy} : null;
  media.command = (name, args) => name === "policy_propose" ? {
    id: "proposal", project_id: project, project_revision: 3, policy_revision: 5, state: "proposed", mode: args.mode, digest,
    policy: args.policy, affected_tasks: [], active_rounds: [], submitted_rounds: [], denied_future_claims: [], warning: "Review.",
  } : null;
  const settingsPath = "/v1/projects/" + projectSelector(project) + "/settings";
  await tab.run((path, id) => {
    const next = window.fetch;
    window.fetch = (url, init) => url === path ? Promise.resolve(Response.json({data: {id, revision: 3, policy_revision: 5}})) : next(url, init);
  }, settingsPath, project);
  await press(tab, "Settings");
  await press(tab, settings);
  await press(tab, "Workflow and routing");
  await tab.until("routing form", () => Boolean(document.querySelector('dialog[open] [name="routing_preset"]:enabled')));
  await fill(tab, {codex: false, claude: false, gemini: true, human_approval: true, mode: "future_attempts"});
  await tab.until("proposal preview", () => document.querySelector("dialog[open]")?.innerText.includes("Proposed policy"));
  assert.match(sent[0].url, /policy_propose$/);
  assert.equal(sent[0].args.expected_revision, 3);
  assert.deepEqual(sent[0].args.policy.allowed_providers, ["gemini"]);
  assert.deepEqual(sent[0].args.policy.required_gates, ["review", "human_approval"]);
  await press(tab, "Apply policy");
  await fill(tab, {reason: "Reviewed"});
  await tab.until("apply receipt", () => Boolean(document.querySelector("dialog pre")));
  await press(tab, "Close");
  assert.match(sent[1].url, /policy_apply$/);
  assert.deepEqual(sent[1].args, {expected_revision: 3, proposal_id: "proposal", digest, reason: "Reviewed"});
  assert.deepEqual(tab.problems, []);
});

test("Chromium binds missing storage settlements and retention changes to exact records", {skip}, async t => {
  const {tab, sent, media} = await openPage(t, "tickets");
  const missing = {family: "attachment", record_id: "rec", relative_path: "evidence/photo.png"};
  media.readOwner = method => method === "storage_missing_list" ? {
    project_id: project, files: [{...missing, project_id: project, revision: 4, state: "unsettled"}],
  } : null;
  await press(tab, "Settings");
  await press(tab, storage);
  await tab.until("storage dialog", () => document.querySelector("dialog[open]")?.innerText.includes("Missing files"));
  assert.equal(await tab.run(() => document.querySelector("dialog[open]").innerText.includes("Apply retention answer")), false);
  await press(tab, "Missing files");
  await press(tab, "Confirm missing storage item");
  await press(tab, "Confirm missing storage item");
  await tab.until("loss recorded", () => document.querySelector("dialog[open]")?.innerText.includes("Loss recorded."));
  await press(tab, "Close");
  assert.match(sent[0].url, /storage_missing_settle$/);
  assert.deepEqual(sent[0].args, {...missing, expected_revision: 4});
  assert.equal(sent[0].project_id, project);
  await press(tab, "Settings");
  await press(tab, storage);
  await press(tab, "Save backup retention");
  await fill(tab, {backup_keep_count: 11});
  await tab.until("retention receipt", () => Boolean(document.querySelector("dialog pre")));
  await press(tab, "Close");
  assert.match(sent[1].url, /backup_retention_set$/);
  assert.deepEqual(sent[1].args, {backup_keep_count: 11});
  assert.equal(sent[1].project_id, undefined);
  assert.deepEqual(tab.problems, []);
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
  const {tab, sent, media} = await openPage(t, "media", "app");
  media.item.agent_suggestions[0].disposition = "needs_look";
  await press(tab, "Decide selected item");
  await press(tab, "Dismiss suggestion");
  await fill(tab, {suggestion_id: "old"});
  await tab.until("changed advice", () => document.querySelector("dialog [role=alert]")?.innerText.includes("review changed"));
  assert.equal(sent.length, 0);
  await submit(tab, {suggestion_id: "s"});
  assert.match(sent[0].url, /media_suggestion_dismiss$/);
  assert.deepEqual(sent[0].args, {round_id: "r-1", suggestion_id: "s"});
  Object.assign(media.item, {disposition: "accepted", last_decision_id: "decision", decision: {id: "decision"}});
  await press(tab, "Decide selected item");
  await press(tab, "Withdraw decision");
  await submit(tab, {});
  assert.match(sent[1].url, /media_decision_withdraw$/);
  assert.equal(sent[1].args.items[0].decision_id, "decision");
  assert.equal(sent[1].args.manifest_id, "published");
  assert.equal(sent.length, 2);
});
