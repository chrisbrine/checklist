/* Unit tests for Epics tab list, whole-catalog progress, search generation guard and Epic detail (CL-864 T6: rows 111-116). */
import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";

installDom();
const {EpicCatalogController, cleanText, epicProgress, openNewEpic, renderEpicsView} = await import("./epics-view.js");
const {epicDetailPath, epicMenuItems, epicTicketsPath, renderEpicDetail, requestEpicAction} = await import("./epic-detail.js");
const {TicketHost} = await import("./ticket-intents.js");
const {passesEdge} = await import("./testing/edge.js");

const makeHost = (caps = ["group_form", "new_ticket", "ticket_selection"]) => {
  const calls = [];
  const scope = {__checklistHost: {version: 1, capabilities: caps, request: (kind, payload) => { calls.push({kind, payload}); return {ok: true}; }}};
  return {host: new TicketHost(scope), calls};
};

const sampleEpic = {
  id: "epic-1", project_id: "proj-demo", key: "CL-E1", title: "Shared web and Mac UI",
  summary: "Unify Tickets, Epics and Triages.", revision: "8", status: "active", archived: false,
  ticket_count: "14", completed_count: "9", brief: "Full Epic brief text.", created_at: "2026-12-20T12:00:00Z",
};

test("epicProgress uses whole-catalog server counts and never guesses completed_count on older servers", () => {
  const full = epicProgress({ticket_count: "14", completed_count: "9"});
  assert.deepEqual([full.done, full.total, full.text], [9, 14, "9 of 14 done"]);
  assert.equal(Math.round(full.ratio * 100), 64);

  const clamped = epicProgress({ticket_count: "3", completed_count: "5"});
  assert.deepEqual([clamped.done, clamped.total, clamped.text], [3, 3, "3 of 3 done"]);

  const oldServer = epicProgress({ticket_count: "14"});
  assert.deepEqual([oldServer.done, oldServer.total, oldServer.ratio, oldServer.text], [null, 14, null, "14 tickets"]);

  const zero = epicProgress({ticket_count: "0", completed_count: "0"});
  assert.deepEqual([zero.done, zero.total, zero.ratio, zero.text], [0, 0, 0, "0 of 0 done"]);
});

test("EpicCatalogController drops late results from an older search generation cleanly (05bc802b)", async () => {
  const pending = [];
  const snapshots = [];
  const controller = new EpicCatalogController({
    debounceMs: 0,
    onChange: snap => snapshots.push(snap),
    fetchPage: (path, meta) => new Promise((resolve, reject) => {
      pending.push({path, meta, resolve, reject});
    }),
  });

  const firstRun = controller.setProject("proj-demo");
  const secondRun = controller.setSearch("shared", {immediate: true});
  const thirdRun = controller.setSearch("triage", {immediate: true});
  assert.equal(pending.length, 3);
  assert.equal(pending[0].meta.signal.aborted, true);
  assert.equal(pending[1].meta.signal.aborted, true);
  assert.equal(pending[2].meta.signal.aborted, false);

  // Latest search resolves first.
  pending[2].resolve({rows: [{...sampleEpic, id: "epic-triage", key: "CL-E9", title: "Triage rollout"}], has_more: false});
  assert.equal(await thirdRun, true);
  assert.deepEqual(controller.rows.map(r => r.id), ["epic-triage"]);

  // Stale first and second searches resolve late and MUST be dropped.
  pending[0].resolve({rows: [{...sampleEpic, id: "epic-stale-1", key: "CL-E1", title: "Stale 1"}], has_more: true, next_cursor: "c1"});
  pending[1].resolve({rows: [{...sampleEpic, id: "epic-stale-2", key: "CL-E2", title: "Stale 2"}], has_more: false});
  assert.equal(await firstRun, false);
  assert.equal(await secondRun, false);
  assert.deepEqual(controller.rows.map(r => r.id), ["epic-triage"]);
  assert.equal(controller.nextCursor, null);
  assert.ok(snapshots.length > 0);
  controller.dispose();
});

test("EpicCatalogController handles paging, CURSOR_RESET restart and archived toggle", async () => {
  let calls = 0;
  const controller = new EpicCatalogController({
    debounceMs: 0,
    fetchPage: async (path, {cursor}) => {
      calls += 1;
      assert.ok(passesEdge(path), path);
      if (cursor === "c1" && calls === 2) {
        const err = new Error("Cursor reset");
        err.code = "CURSOR_RESET";
        throw err;
      }
      if (!cursor) return {rows: [sampleEpic], has_more: true, next_cursor: "c1"};
      return {rows: [{...sampleEpic, id: "epic-2", key: "CL-E2", title: "Second Epic"}], has_more: false};
    },
  });
  await controller.setProject("proj-demo");
  assert.equal(controller.rows.length, 1);
  // First loadMore hits CURSOR_RESET -> restarts from page 1 automatically.
  await controller.loadMore();
  assert.equal(calls, 3);
  assert.equal(controller.rows.length, 1);
  // Next loadMore succeeds and appends unique row.
  await controller.loadMore();
  assert.deepEqual(controller.rows.map(r => r.id), ["epic-1", "epic-2"]);
  await controller.setArchived(true);
  assert.equal(controller.archived, true);
});

test("renderEpicsView hides write buttons in browser, strips bidi, hides raw IDs and sends new Epic intent on desktop", async () => {
  const hostileEpic = {...sampleEpic, id: "secret-uuid-999", title: "UI\u202EPlan", summary: "Summary text"};
  const browserView = renderEpicsView({project: "proj-demo", rows: [hostileEpic], text: "", archived: false}, {host: null});
  assert.equal(browserView.querySelector('[data-key="epics:new"]'), null, "browser draws no New Epic button");
  assert.ok(!browserView.textContent.includes("secret-uuid-999"), "no raw Epic ID in list row");
  assert.ok(!/[\u202A-\u202E]/.test(browserView.textContent), "bidi controls stripped");
  assert.ok(browserView.textContent.includes("9 of 14 done"));

  const {host, calls} = makeHost();
  const desktopView = renderEpicsView({project: "proj-demo", rows: [sampleEpic], text: "", archived: false}, {host});
  const newBtn = desktopView.querySelector('[data-key="epics:new"]');
  assert.ok(newBtn, "desktop shows New Epic button");
  assert.equal(await openNewEpic(host, "proj-demo"), true);
  assert.deepEqual(calls[0], {kind: "group_form", payload: {project_id: "proj-demo", group: "epic", form: "new"}});
});

test("renderEpicDetail validates edge routes, desktop action intents, Open/Closed tickets and folded Details", async () => {
  assert.ok(passesEdge(epicDetailPath("proj-demo", "epic-1")));
  assert.ok(passesEdge(epicTicketsPath("proj-demo", "epic-1", "open")));
  assert.ok(passesEdge(epicTicketsPath("proj-demo", "epic-1", "closed")));

  const {host, calls} = makeHost();
  const items = epicMenuItems(sampleEpic, host);
  assert.deepEqual(items.map(i => i.id), ["edit", "new_ticket", "move_in", "move_out", "archive"]);
  assert.equal(items.at(-1).danger, true);

  const archivedItems = epicMenuItems({...sampleEpic, archived: true}, host);
  assert.deepEqual(archivedItems.map(i => i.id), ["edit", "archive"]);
  assert.equal(archivedItems.at(-1).danger, false);
  assert.deepEqual(epicMenuItems(sampleEpic, null), []);

  await requestEpicAction(host, sampleEpic, "move_in");
  await requestEpicAction(host, sampleEpic, "new_ticket");
  assert.deepEqual(calls, [
    {kind: "group_form", payload: {project_id: "proj-demo", group: "epic", group_id: "epic-1", revision: "8", form: "move_in"}},
    {kind: "new_ticket", payload: {project_id: "proj-demo", epic_id: "epic-1"}},
  ]);

  const folded = renderEpicDetail(sampleEpic, {
    detailsOpen: false,
    tickets: {surface: "open", rows: [{id: "task-1", project_id: "proj-demo", key: "CL-101", title: "Ticket 1", status_name: "Blocked", status_category: "blocked"}]},
  });
  assert.ok(!folded.textContent.includes("epic-1"), "raw Epic ID stays hidden while Details is folded");
  assert.ok(folded.textContent.includes("CL-101"));

  const expanded = renderEpicDetail(sampleEpic, {detailsOpen: true, tickets: {surface: "closed", rows: []}});
  assert.ok(expanded.textContent.includes("epic-1"), "Epic ID appears inside expanded Details");
  assert.ok(expanded.textContent.includes("No closed tickets in this Epic."));
  assert.equal(cleanText("a\u202Eb\0c"), "abc");
});
