import assert from "node:assert/strict";
import {test} from "node:test";
import {field, request, useBench} from "./needs-you-bench.test.js";
import {backup, fill, openPage, press, project, skip, submit} from "./testing/owner-browser.js";

async function settings(tab, section, label, values) {
  await press(tab, "Settings");
  await press(tab, section);
  await press(tab, label);
  await submit(tab, values);
}

async function download(tab, action) {
  await press(tab, "Settings");
  await press(tab, "Storage and backups");
  await press(tab, action);
  await fill(tab, {});
  await tab.until("download link", () => Boolean(document.querySelector("dialog a[download]")));
  const result = await tab.run(async () => (await fetch(document.querySelector("dialog a[download]").href)).json());
  await press(tab, "Close");
  return result;
}

test("Chromium exports current project JSON through the desktop adapter", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets", "app");
  const data = await download(tab, "Export project");
  assert.deepEqual(data, {project: {id: project}});
  assert.equal(sent[0].url, "/v1/commands/export_project");
  assert.deepEqual(tab.problems, []);
});

test("Chromium creates tickets and groups, changes settings, syncs and backs up from the same shell", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  assert.ok(await tab.run(() => [".rail", ".topbar"].every(sel => document.querySelector(sel).checkVisibility())));
  await press(tab, "Settings");
  await press(tab, "New ticket");
  await submit(tab, {title: "First ticket", epic_id: "epic", brief: "Acceptance"});
  await settings(tab, "Epics and Triages", "New Epic", {name: "Spring"});
  await settings(tab, "Epics and Triages", "New Triage", {name: "Monday"});
  await settings(tab, "Project settings", "Save settings", {rule: "owner_only"});
  await settings(tab, "Integrations", "Check project now", {});
  const saved = await download(tab, "Create backup");
  assert.equal(saved.backup_id, backup.backup_id);
  assert.equal(saved.manifest_sha256, backup.manifest_sha256);
  assert.deepEqual(sent.map(row => row.url.split("/").at(-1)), ["task_create", "epic_create", "triage_create",
    "project_settings_save", "integration_check_start", "backup_create"]);
  assert.equal(sent[0].project_id, project);
  assert.equal(sent[3].args.expected_revision, 3);
  assert.equal(sent[3].args.policy.agent_rule_changes, "owner_only");
  assert.equal(sent[5].project_id, undefined);
  assert.ok(sent.every(row => row.csrf === "A".repeat(43)));
  assert.equal(new Set(sent.map(row => row.command_id)).size, sent.length);
  await press(tab, "Settings");
  await press(tab, "Appearance and updates");
  assert.deepEqual(await tab.run(() => [...document.querySelectorAll("dialog select:last-of-type")].at(-1).options.length), 2);
  assert.deepEqual(tab.problems, []);
});

test("Settings waits for a delayed project refresh before opening Integrations", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await settings(tab, "Epics and Triages", "New Triage", {name: "Monday"});
  await tab.run(() => {
    const original = window.fetch;
    window.fetch = async (path, init) => {
      const result = await original(path, init);
      if (new URL(path, location.href).pathname === "/v1/workspace/bootstrap") {
        window.fetch = original;
        await new Promise(resolve => { window.releaseSettings = resolve; });
      }
      return result;
    };
  });
  await settings(tab, "Project settings", "Save settings", {rule: "owner_only"});
  await tab.until("held workspace response", () => Boolean(window.releaseSettings));
  const blocked = await tab.run(() => {
    const button = [...document.querySelectorAll(".owner-tools button")].find(node => node.textContent === "Settings");
    button.click();
    return button.disabled && !document.querySelector("dialog[open]");
  });
  await tab.run(() => window.releaseSettings());
  assert.ok(blocked, "Settings must not accept a click while the session is inactive");
  await settings(tab, "Integrations", "Check project now", {});
  assert.deepEqual(sent.map(row => row.url.split("/").at(-1)), ["triage_create", "project_settings_save", "integration_check_start"]);
  assert.deepEqual(tab.problems, []);
});

test("Chromium can undo a bulk edit using the exact applied revisions", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await tab.until("ticket rows", () => Boolean(document.querySelector("button.ticket")));
  await press(tab, "Select");
  await press(tab, "Select shown");
  await press(tab, "Tags…");
  await submit(tab, {add: "release"});
  await press(tab, "Undo…");
  await submit(tab, {});
  assert.deepEqual(sent.map(row => row.args.preview), [true, false, false]);
  assert.equal(sent[2].url, "/v1/commands/task_bulk_undo");
  assert.equal(sent[2].args.original_command_id, sent[1].command_id);
  assert.ok(sent[2].args.tasks.every(row => row.expected_revision === 11));
  assert.deepEqual(tab.problems, []);
});

let setup;
useBench(value => { setup = value; });
test("Chromium answers in Needs You with the full owner grant", {skip}, async () => {
  const {bench, tab, state} = setup;
  await tab.send("Page.addScriptToEvaluateOnNewDocument", {source: `
    window.saved = [];
    window.cleared = [];
    window.checklistDrafts = {
      get: async key => key[3] === "time" ? "Evening" : "",
      set: async (key, value) => saved.push([key, value]),
      clear: async (key, value) => cleared.push([key, value]),
    };`});
  const questions = [field("q", "Which day?", "text"), field("time", "Which time?", "text")];
  await bench.open({requests: [request("first", "Preferred time", questions)]}, {grants: ["*"]});
  await tab.send("Emulation.setFocusEmulationEnabled", {enabled: true});
  await tab.run(() => document.querySelector('[data-key="field:time:text"]').focus());
  await tab.until("restore the time", () => document.querySelector('[data-key="field:time:text"]').value === "Evening");
  await bench.write("field:q:text", "Tomorrow");
  await bench.press("action:answer");
  await tab.until("answer", () => document.querySelector(".ask-empty")?.innerText === "Nothing needs you.");
  assert.deepEqual(state.commands[0].args.answers.map(answer => answer.text), ["Tomorrow", "Evening"]);
  const keys = ["q", "time"].map(id => ["alpha", "req-first", "907", id]);
  assert.deepEqual(await tab.run(() => saved.at(-1)), [keys[0], "Tomorrow"]);
  assert.deepEqual(await tab.run(() => cleared), [[keys[0], "Tomorrow"], [keys[1], "Evening"]]);
});

async function desktopShell(tab) {
  return tab.run(() => {
    const {readOnly, actions, chrome} = window.checklistDesktop.capabilities;
    const visible = selector => Boolean(document.querySelector(selector)?.checkVisibility());
    return {chrome, readOnly, actions, workspace: document.documentElement.dataset.workspace,
      rail: visible(".rail"), topbar: visible(".topbar"), create: visible(".owner-controls .primary")};
  });
}

test("Chromium app chrome keeps both panes and edits a displayed ticket inline and in a dialog", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets", "app");
  assert.deepEqual(await desktopShell(tab), {chrome: "app", readOnly: false, actions: ["*"], workspace: "full",
    rail: true, topbar: true, create: false});
  await tab.until("the ticket group", () => Boolean(document.querySelector('button[data-key^="triage:"]')));
  await tab.run(() => document.querySelector('button[data-key^="triage:"]').click());
  await tab.until("a displayed ticket", () => {
    const ticket = document.querySelector('button.ticket[data-key*="ticket-one"]');
    ticket?.click();
    return Boolean(ticket);
  });
  await tab.until("priority field", () => Boolean(document.querySelector('#detail select[aria-label="Priority"]')));
  await tab.run(() => {
    const field = document.querySelector('#detail select[aria-label="Priority"]');
    field.value = "high";
    field.dispatchEvent(new Event("change", {bubbles: true}));
  });
  await tab.until("priority receipt", () => document.querySelector("#detail").innerText.includes("Change saved."));
  await tab.run(() => document.querySelector('[data-key="detail:more"]').click());
  await press(tab, "Edit…");
  await submit(tab, {title: "Changed title"});
  assert.deepEqual(sent.map(command => command.args.task_id), ["ticket-one", "ticket-one"]);
  assert.equal(sent[0].args.patch.priority, "high");
  assert.ok(sent.every(row => row.csrf === undefined));
  assert.equal(sent[1].args.patch.title, "Changed title");
  assert.deepEqual(tab.problems, []);
});

test("Chromium full read-only desktop workspace shows navigation and refuses owner actions", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets", "app", {actions: []});
  await tab.until("read-only ticket rows", () => document.querySelector("button.ticket"));
  assert.deepEqual(await desktopShell(tab), {chrome: "app", readOnly: false, actions: [], workspace: "full",
    rail: true, topbar: true, create: false});
  assert.equal(sent.length, 0);
});

test("Chromium keeps legacy read-only Mac pages embedded without a second shell or write grants", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets", "host", {readOnly: true, actions: []});
  await tab.until("embedded ticket rows", () => document.querySelector("button.ticket"));
  assert.deepEqual(await desktopShell(tab), {chrome: "host", readOnly: true, actions: [], workspace: "embedded",
    rail: false, topbar: false, create: false});
  assert.equal(await tab.run(() => document.querySelector(".owner-controls") === null), true);
  assert.equal(sent.length, 0);
});

test("Chromium renames a computer and stages an icon through the owner HTTP routes", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await settings(tab, "Devices and access", "Rename computer", {computer_id: "workstation", name: "Studio"});
  await press(tab, "Settings");
  await press(tab, "Project settings");
  await press(tab, "Upload icon");
  await tab.run(() => {
    const file = document.querySelector("dialog input[type=file]");
    const drop = new DataTransfer();
    drop.items.add(new File(["abc"], "icon.png", {type: "image/png"}));
    file.files = drop.files;
  });
  await submit(tab, {});
  assert.equal(sent[0].url, "/v1/auth/computers/workstation/rename");
  assert.deepEqual(sent[0].args, {name: "Studio"});
  assert.equal(sent[1].args.kind, "project_icon");
  assert.deepEqual([sent[2].method, sent[2].bytes], ["PUT", 3]);
  assert.match(sent[3].url, /\/commit$/);
  assert.equal(sent[4].url, "/v1/commands/project_icon_import");
  assert.equal(sent[4].args.staged_upload, sent[2].url.split("/").at(-1));
  assert.ok(sent.every(row => row.csrf === "A".repeat(43)));
  assert.deepEqual(tab.problems, []);
});

test("Chromium quick capture accepts picker, pasted and dropped files and allows removal before creation", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await press(tab, "Settings");
  await press(tab, "New ticket");
  await tab.run(() => {
    const form = document.querySelector("form[data-owner=task_create]");
    const picker = form.querySelector("input[type=file]");
    const transfer = name => {
      const data = new DataTransfer();
      data.items.add(new File([name], name));
      return data;
    };
    picker.files = transfer("picker.txt").files;
    picker.dispatchEvent(new Event("change"));
    const paste = transfer("paste.png");
    paste.items.add(new File(["ignored"], "ignored.txt"));
    form.querySelector("textarea").dispatchEvent(new ClipboardEvent("paste", {clipboardData: paste, bubbles: true}));
    form.dispatchEvent(new DragEvent("drop", {dataTransfer: transfer("drop.txt")}));
    form.querySelector('[aria-label="Remove ignored.txt"]').click();
  });
  assert.equal(sent.length, 0);
  await submit(tab, {title: "Capture", epic_id: "e"});
  assert.equal(sent[0].url, "/v1/commands/task_create");
  const attached = sent.filter(row => row.url.endsWith("attachment_add"));
  assert.deepEqual(attached.map(row => row.args.name), ["picker.txt", "paste.png", "drop.txt"]);
  assert.ok(attached.every(row => row.args.task_id === "created"));
  assert.equal(sent.filter(row => row.method === "PUT").length, 3);
  assert.deepEqual(tab.problems, []);
});

test("Chromium submits half-hour checks and edits only the selected integration link fields", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await settings(tab, "Integrations", "Save check schedule", {expected_revision: 2, integration_check_interval_hours: 0.5});
  assert.equal(sent[0].args.integration_check_interval_hours, 0.5);
  for (const patch of [{per_run_cap: 37}, {enable_webhook: false}]) {
    await press(tab, "Settings");
    await press(tab, "Integrations");
    await press(tab, "Edit link");
    await fill(tab, {link_id: "link"});
    await tab.until("current link", () => document.querySelector("dialog input[name=enable_webhook]")?.checked);
    await submit(tab, patch);
    assert.deepEqual(sent.at(-1).args, {link_id: "link", expected_revision: 17, ...patch});
  }
});
