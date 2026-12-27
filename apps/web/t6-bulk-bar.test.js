/* Unit & security tests for desktop bulk bar, zero browser bulk write authority and 200-ticket limits (CL-864 T6: rows 64-66). */
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {join} from "node:path";
import {test} from "node:test";
import {fileURLToPath} from "node:url";
import {installDom} from "./testing/fake-dom.js";

installDom();
const {bulkBarActions, bulkCountText, canUseBulkBar, openBulkSheet, renderBulkBar, resolveBulkSelection} = await import("./bulk-bar.js");
const {TicketHost} = await import("./ticket-intents.js");

const webRoot = fileURLToPath(new URL("./", import.meta.url));

function bulkHostWith(capabilities) {
  const log = [];
  return {
    host: new TicketHost({__checklistHost: {version: 1, capabilities, request: (kind, payload) => (log.push({kind, payload}), {ok: true})}}),
    calls: log,
  };
}

test("browser has zero bulk write authority: no bar rendered, openBulkSheet refuses, zero bulk command POST code", async () => {
  assert.equal(canUseBulkBar(null), false);
  assert.equal(canUseBulkBar({available: false, can: () => true}), false);
  const {host: noBulkHost} = bulkHostWith(["ticket_selection"]);
  assert.equal(canUseBulkBar(noBulkHost), false);

  const items = [{project_id: "proj-demo", id: "task-1"}];
  assert.equal(renderBulkBar(items, {host: null}), null, "browser renders no bulk bar");
  assert.equal(renderBulkBar(items, {host: noBulkHost}), null, "host without bulk_form renders no bulk bar");

  await assert.rejects(() => openBulkSheet(null, {projectId: "proj-demo", taskIds: ["task-1"], change: "status"}), /desktop app/i);
  await assert.rejects(() => openBulkSheet(noBulkHost, {projectId: "proj-demo", taskIds: ["task-1"], change: "archive"}), /desktop app/i);

  // Static audit across all 5 T6 web modules: zero direct bulk command POSTs or fetch calls.
  for (const name of ["epics-view.js", "epic-detail.js", "triage-detail.js", "batch-view.js", "bulk-bar.js"]) {
    const src = readFileSync(join(webRoot, name), "utf8");
    assert.ok(!src.includes("task_bulk_edit"), `${name} must never reference task_bulk_edit`);
    assert.ok(!src.includes("task_bulk_undo"), `${name} must never reference task_bulk_undo`);
    assert.ok(!src.includes("/v1/commands/"), `${name} must never call /v1/commands/`);
  }
});

test("resolveBulkSelection enforces single-project scope and 200-ticket cap without exposing IDs", () => {
  const many = Array.from({length: 250}, (_, i) => ({project_id: "proj-demo", id: `task-${i + 1}`}));
  const capped = resolveBulkSelection(many);
  assert.equal(capped.totalSelected, 250);
  assert.equal(capped.eligibleCount, 200);
  assert.equal(capped.capped, true);
  assert.equal(capped.crossProject, false);
  assert.equal(bulkCountText(capped), "250 selected · first 200 eligible");

  const mixed = [
    {project_id: "proj-a", id: "t1"},
    {project_id: "proj-a", id: "t2"},
    {project_id: "proj-b", id: "t3"},
    {project_id: "proj-a", id: "t1"}, // duplicate ignored
  ];
  const single = resolveBulkSelection(mixed);
  assert.deepEqual(single.ids, ["t1", "t2"]);
  assert.equal(single.projectId, "proj-a");
  assert.equal(single.crossProject, true);
  assert.equal(bulkCountText(single), "3 selected · 2 in one project");
});

test("desktop bulk bar opens native sheet without preview, defaults Status to Queue, and passes 200 tickets cleanly", async () => {
  assert.equal(bulkBarActions.find(a => a.change === "status").defaultChoice, "Queue");
  assert.equal(bulkBarActions.find(a => a.change === "archive").defaultChoice, "Archive");

  const {host, calls} = bulkHostWith(["bulk_form"]);
  const twoHundred = Array.from({length: 200}, (_, i) => ({project_id: "proj-demo", id: `task-${i + 1}`}));
  const bar = renderBulkBar(twoHundred, {host, hasUndo: true, onSelectShown: () => {}, onClear: () => {}, onExit: () => {}});
  assert.ok(bar);
  assert.ok(bar.textContent.includes("200 selected"));
  assert.ok(!bar.textContent.includes("task-1"), "bulk bar never prints raw task IDs");
  assert.ok(!bar.textContent.includes("proj-demo"), "bulk bar never prints raw project IDs");

  // Click Status... -> sends bulk_form intent with 200 IDs and ZERO preview/revision fields.
  const statusBtn = bar.querySelector('[data-key="bulk:status"]');
  statusBtn.listeners.get("click")[0]();
  await Promise.resolve();
  assert.equal(calls.length, 1);
  assert.equal(calls[0].kind, "bulk_form");
  assert.equal(calls[0].payload.project_id, "proj-demo");
  assert.equal(calls[0].payload.change, "status");
  assert.equal(JSON.parse(calls[0].payload.task_ids).length, 200);
  assert.equal(Object.hasOwn(calls[0].payload, "preview"), false);
  assert.equal(Object.hasOwn(calls[0].payload, "revisions"), false);

  // Undo and Recover omit task_ids.
  await openBulkSheet(host, {projectId: "proj-demo", change: "undo"});
  await openBulkSheet(host, {projectId: "proj-demo", change: "recover"});
  assert.deepEqual(calls[1], {kind: "bulk_form", payload: {project_id: "proj-demo", change: "undo"}});
  assert.deepEqual(calls[2], {kind: "bulk_form", payload: {project_id: "proj-demo", change: "recover"}});

  // 201 tickets or empty selection rejected cleanly.
  const tooMany = Array.from({length: 201}, (_, i) => `t-${i}`);
  await assert.rejects(() => openBulkSheet(host, {projectId: "proj-demo", taskIds: tooMany, change: "status"}), RangeError);
  await assert.rejects(() => openBulkSheet(host, {projectId: "proj-demo", taskIds: [], change: "status"}), RangeError);
  await assert.rejects(() => openBulkSheet(host, {projectId: "proj-demo", taskIds: ["t1"], change: "delete"}), TypeError);
});
