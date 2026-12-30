import {readFileSync} from "node:fs";
import assert from "node:assert/strict";
import {test} from "node:test";
import {fill, openPage, press, project, skip, submit} from "./testing/owner-browser.js";

test("Chromium Ctrl+F and Command+F request All Tickets for key, title, brief and note matches", {skip}, async t => {
  const {tab} = await openPage(t, "tickets");
  await tab.run(async project => {
    const original = window.fetch;
    const {ticketReads} = await import("./ticket-routes.js");
    const {data} = await (await original(ticketReads.tickets(project))).json();
    const source = data.tickets_page.units.find(unit => unit.ticket).ticket;
    const fixtures = ["key", "title", "brief", "note"].map((field, index) => ({
      ticket: {...source, id: "t-" + index, project_id: index % 2 ? "other-project" : project,
        triage_id: null, epic_id: null, title: "Result " + index, key: "EX-" + index},
      field, value: ["EX-0", "Result 1", "Brief needle", "Note needle"][index],
    }));
    window.queries = [];
    window.fetch = (path, init) => {
      const url = new URL(path, location.href);
      if (url.pathname !== "/v1/tickets") return original(path, init);
      const needle = url.searchParams.get("text");
      const results = fixtures.filter(row => row.value === needle);
      queries.push([url.pathname, needle, ...results.map(result => result.field)]);
      const count = String(results.length);
      return Response.json({data: {schema_version: 1, tickets_page: {project_id: null, has_more: false, next_cursor: null,
        facets: {statuses: [], tags: [], epics: [], triages: []},
        units: results.map(({ticket}) => ({kind: "ticket", ticket})),
        counts: {scoped: "4", matched: count, categories: [{category: "queued", count}]}}}});
    };
  }, project);
  for (const [i, needle] of ["EX-0", "Result 1", "Brief needle", "Note needle"].entries()) {
    await tab.send("Input.dispatchKeyEvent", {type: "keyDown", key: "f", code: "KeyF", modifiers: i % 2 ? 4 : 2});
    assert.equal(await tab.run(() => document.activeElement.getAttribute("aria-label")), "Search all tickets");
    await tab.run(text => { const input = document.activeElement; input.value = text; input.form.requestSubmit(); }, needle);
    await tab.until(needle, index => [...document.querySelectorAll("button.ticket")].some(node => node.innerText.includes("Result " + index)), i);
  }
  assert.deepEqual(await tab.run(() => queries.filter(row => row.length === 3).map(row => row[2])), ["key", "title", "brief", "note"]);
  assert.deepEqual(tab.problems, []);
});

async function selectAll(tab) {
  await tab.until("expand", () => {
    const group = document.querySelector('button[data-key^="triage:"]');
    group?.click();
    return Boolean(group);
  });
  await tab.until("two tickets", () => document.querySelectorAll("button.ticket").length === 2);
  await press(tab, "Select");
  await press(tab, "Select shown");
  await press(tab, "Status…");
}

for (const to of ["ready", "draft"]) {
  test("Chromium previews " + to + ", skips a refusal and undoes only the applied revision", {skip}, async t => {
    const {tab, sent} = await openPage(t, "tickets");
    await selectAll(tab);
    await tab.run(() => {
      const original = window.fetch;
      window.fetch = async (path, init) => {
        const response = await original(path, init);
        if (!String(path).endsWith("task_bulk_edit")) return response;
        const json = await response.json();
        if (JSON.parse(init.body).args.preview) {
          Object.assign(json.result.rows[1], {eligible: false, reason: "Already handled"});
        }
        return Response.json(json);
      };
    });
    await fill(tab, {action: to});
    await tab.until("refused ticket", () => document.querySelector("dialog[open]")?.innerText.includes("Already handled"));
    assert.equal(sent.length, 1);
    assert.deepEqual(sent[0].args.changes, {kind: "readiness", to});
    await press(tab, "Apply eligible only");
    await tab.until("exact receipt", () => document.querySelector("dialog")?.innerText.includes("1 changed · 1 skipped"));
    await press(tab, "Undo changes");
    await press(tab, "Confirm Undo");
    await tab.until("compensation", () => !document.querySelector("dialog[open]"));
    assert.deepEqual(sent[1].args.tasks, [sent[0].args.tasks[0]]);
    assert.equal(sent[2].url, "/v1/commands/task_bulk_undo");
    assert.deepEqual(sent[2].args, {original_command_id: sent[1].command_id, preview: false,
      tasks: [{task_id: sent[1].args.tasks[0].task_id, expected_revision: 11}]});
    assert.deepEqual(tab.problems, []);
  });
}

test("Chromium reviews cancellation and reopening with reasons before applying the displayed targets", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await selectAll(tab);
  for (const action of ["cancel", "reopen"]) {
    if (action === "reopen") await press(tab, "Status…");
    await fill(tab, {action, reason: "Owner reviewed"});
    await press(tab, "Apply changes");
    await tab.until("receipt", () => document.querySelector("dialog[open]")?.innerText.includes("2 changed"));
    await press(tab, "Close");
    const [preview, apply] = sent.slice(-2);
    assert.deepEqual(preview.args.changes, {kind: "status", action, reason: "Owner reviewed"});
    assert.deepEqual(apply.args, {...preview.args, preview: false});
  }
});

async function groupHarness(t, versioned = false) {
  const {tab} = await openPage(t, "tickets");
  if (versioned) await installWriters(tab);
  else await tab.run(() => {
    const drafts = new Map();
    window.checklistDrafts = {
      get: async key => drafts.get(String(key)),
      set: async (key, text) => drafts.set(String(key), text),
      clear: async key => drafts.delete(String(key)),
    };
  });
  await tab.run(async id => {
    const {openActions} = await import("./owner-dialog.js");
    const {groupForms} = await import("./owner-group-forms.js");
    window.groupWrites = [];
    const app = {state: {projects: [{id, writable_actions: ["*"]}]}, owner: {refresh() {}},
      writes: {forms: new Map(), unresolved() {}, discard() {}, submit(key, method, project, args) {
        groupWrites.push({method, project, args});
        return {result: {id: "one"}};
      }}};
    window.openGroup = (group, revision, orchestration) => {
      const record = {project_id: id, id: "one", revision, title: "Original", brief: "Start", orchestration};
      const forms = groupForms(group, record);
      openActions(app, id, "Group actions", [group === "epic" ? forms.edit : forms.orchestrate]);
    };
  }, project);
  return tab;
}

test("Chromium restores an interrupted Epic draft, compares a new revision and saves the reviewed changes", {skip}, async t => {
  const tab = await groupHarness(t);
  await tab.run(() => openGroup("epic", "10"));
  await tab.run(() => {
    const {name, description} = document.querySelector("dialog form").elements;
    name.value = "Revised";
    description.value = "Milestones";
    name.dispatchEvent(new Event("input", {bubbles: true}));
  });
  await press(tab, "Close");
  await tab.run(() => openGroup("epic", "10"));
  assert.equal(await tab.run(() => document.querySelector("dialog[open] [name=description]").value), "Milestones");
  await press(tab, "Close");
  await tab.run(() => openGroup("epic", "11"));
  assert.ok(await tab.run(() => document.querySelector("dialog[open] fieldset").disabled));
  await press(tab, "Restore my changes");
  await submit(tab, {});
  assert.deepEqual(await tab.run(() => groupWrites), [{method: "epic_edit", project,
    args: {epic_id: "one", expected_revision: 11, name: "Revised", description: "Milestones"}}]);
});

test("Chromium waits for the previous Epic draft write when immediately reopening", {skip}, async t => {
  const tab = await groupHarness(t);
  await tab.run(() => {
    const save = checklistDrafts.set;
    const pending = new Promise(resolve => { window.finishSave = resolve; });
    checklistDrafts.set = async (...args) => { await pending; return save(...args); };
    openGroup("epic", "10");
  });
  await typeName(tab, "Updated");
  await press(tab, "Close");
  await tab.run(() => openGroup("epic", "10"));
  assert.equal(await tab.run(() => document.querySelector("dialog[open] fieldset").disabled), true);
  await tab.run(() => finishSave());
  await tab.until("saved changes", () => document.querySelector("dialog[open] [name=name]").value === "Updated");
  assert.deepEqual(tab.problems, []);
});

test("Chromium shows only state-relevant Triage actions and keeps worker actions unavailable to the owner", {skip}, async t => {
  const tab = await groupHarness(t);
  for (const [state, connection, expected] of [
    ["plan", null, ["start"]], ["finished", null, ["start"]], ["active", "recovery_required", ["resume", "takeover", "finish"]],
    ["active", "current", ["checkpoint", "takeover", "finish"]],
  ]) {
    await tab.run((state, connection) => openGroup("triage", "13", {state, connection}), state, connection);
    const options = await tab.run(() => [...document.querySelectorAll("dialog[open] option")].map(o => [o.value, o.disabled]));
    assert.deepEqual(options, expected.map(name => [name, name !== "finish"]));
    if (connection !== "current") await press(tab, "Close");
  }
  await submit(tab, {reason: "Ready to wrap up"});
  assert.deepEqual(await tab.run(() => groupWrites[0].args), {triage_id: "one", expected_revision: 13, action: "finish", reason: "Ready to wrap up"});
});

// Two independent instances of the shipped adapter share a controlled reply
// store with the same version, generation and per-view rules as drafts.rs.
async function installWriters(tab) {
  await tab.run(() => {
    window.saved = {draftVersion: "0", generation: "0", text: null, alternatives: {}};
    window.calls = [];
    function retain(view, {resolve, clear, text}) {
      if (resolve === undefined && !clear && text) {
        saved.alternatives[view] = text;
        saved.generation = String(Number(saved.generation) + 1);
      }
      return {...structuredClone(saved), conflict: true};
    }
    window.reply = (view, raw) => {
      const change = JSON.parse(raw.slice("draft:".length));
      const {text, draftVersion, clear, resolve, key} = change;
      window.parts = JSON.parse(key);
      if (text === null) return structuredClone(saved);
      calls.push([view, draftVersion, resolve, clear]);
      const stale = draftVersion !== saved.draftVersion || (clear && saved.text !== text);
      if (stale || (resolve !== undefined && resolve !== saved.generation)) return retain(view, change);
      if (resolve !== undefined) saved.alternatives = {};
      saved.text = clear ? null : text || null;
      saved.draftVersion = String(Number(saved.draftVersion) + 1);
      return structuredClone(saved);
    };
  });
  const source = readFileSync(new URL("../desktop/src/drafts.js", import.meta.url), "utf8");
  const {exceptionDetails} = await tab.send("Runtime.evaluate", {expression: `
    window.writer = view => {
      const window = {}, desktop = {capabilities: {place: "main"}}, place = raw => reply(view, raw);
      ${source}
      return window.checklistDrafts;
    };
    window.other = writer("A");
    window.checklistDrafts = writer("B");
  `});
  assert.equal(exceptionDetails?.exception?.description, undefined);
}

async function typeName(tab, text) {
  await tab.run(value => {
    const name = document.querySelector("dialog[open] [name=name]");
    name.value = value;
    name.dispatchEvent(new Event("input", {bubbles: true}));
  }, text);
}

test("Chromium keeps later competing edits after the winning writer clears and resolves only the displayed snapshot", {skip}, async t => {
  const tab = await groupHarness(t, true);
  await tab.run(() => openGroup("epic", "10"));
  await tab.until("read base", () => window.parts && !document.querySelector("dialog fieldset").disabled);
  await tab.run(async () => {
    const base = await other.read(parts);
    window.winner = JSON.stringify({revision: "10", fields: {name: "Winner"}});
    await other.set(parts, winner, base.draftVersion);
  });
  await typeName(tab, "B1");
  await tab.until("competing draft", () => document.querySelector("dialog").innerText.includes("Winner"));
  await typeName(tab, "B2");
  await tab.until("later edit", () => document.querySelector("dialog").innerText.includes("B2"));
  assert.equal(await tab.run(() => document.querySelector('dialog [type=submit]').disabled), true);
  await press(tab, "Close");
  await tab.run(async () => {
    await other.clear(parts, winner);
    window.loser = checklistDrafts;
    window.checklistDrafts = writer("C");
    openGroup("epic", "10");
  });
  await tab.until("retained alternative", () => document.querySelector("dialog[open]").innerText.includes("B2"));
  assert.equal(await tab.run(() => saved.text), null);
  await tab.run(() => loser.set(parts, JSON.stringify({revision: "10", fields: {name: "B3"}}), "0").catch(() => {}));
  await press(tab, "Keep this edit");
  await tab.until("newer alternative", () => document.querySelector("dialog[open]").innerText.includes("B3"));
  assert.equal(await tab.run(() => saved.text), null);
  await press(tab, "Keep this edit");
  await tab.until("resolved", () => document.querySelector("dialog[open] [name=name]").value === "B3");
  assert.deepEqual(await tab.run(() => calls), [
    ["A", "0", null, false], ["B", "0", null, false], ["B", "0", null, false], ["A", "1", null, true],
    ["B", "0", null, false], ["C", "2", "2", false], ["C", "2", "3", false],
  ]);
  assert.deepEqual(await tab.run(() => saved.alternatives), {});
  await submit(tab, {});
  assert.equal(await tab.run(() => saved.text), null);
  assert.equal(await tab.run(() => groupWrites[0].args.name), "B3");
  assert.deepEqual(tab.problems, []);
});
