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
