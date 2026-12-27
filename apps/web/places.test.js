import assert from "node:assert/strict";
import {test} from "node:test";
import {emptyFacets, makeLiveHarness, makeTicket, okJson, otherProject, otherSelector, project, selector, skip, ui, waitFor} from "./testing/facets-fixture.js";
import {encodeFilter} from "./routes.js";

/* CL-880: while another project or tab opens, the list still has the pages of the one before. A background read, a live change or a wish for more rows
 * that falls in between must not build on them. Replies are held, so nothing here depends on timing. */
const perPage = 5, pages = 3, names = new Map([[selector, project], [otherSelector, otherProject]]);
const envelope = (id, more, rows, extra = {}) => ({schema_version: 1, project_id: id, parent_id: null, has_more: Boolean(more), next_cursor: more, rows, ...extra});
const counts = {open_count: "15", snoozed_count: "0", answered_count: "0"};
const request = (id, name, extra) => ({id, project_id: name, task_id: null, revision: "1", form_revision: "1", kind: "request", target_id: null, round_id: null, title: `${name} ${id}`,
  status: "open", blocking: false, created_at: "2026-12-24T00:00:00Z", ...extra});
const makers = {
  tickets: (rows, id, more, name) => ({schema_version: 1, tickets_page: {project_id: id, has_more: Boolean(more), next_cursor: more, facets: emptyFacets,
    units: rows.map(row => ({kind: "ticket", ticket: makeTicket(row, {project_id: name(row), title: `${name(row)} t${row}`, epic_id: null})})),
    counts: {scoped: "15", matched: "15", categories: [{category: "queued", count: "15"}]}}}),
  epics: (rows, id, more, name) => envelope(id, more, rows.map(row => ({id: `e${row}`, project_id: name(row), key: `E${row}`, title: `${name(row)} e${row}`, summary: "", revision: "1", archived: false,
    status: "active", ticket_count: "1"}))),
  inbox: (rows, id, more, name) => envelope(id, more, rows.map(row => request(`r${row}`, name(row))), counts),
  media: (rows, id, more, name) => envelope(id, more, rows.map(row => request(`m${row}`, name(row), {kind: "media", target_id: "t", round_id: "r", originals: []})), counts),
};

function kindOf({pathname, searchParams}) {
  if (pathname.endsWith("/tickets")) return "tickets";
  if (pathname.endsWith("/epics")) return "epics";
  return pathname === "/v1/workspace" ? (searchParams.has("owner_inbox_kind") ? "media" : "inbox") : null;
}

/** Like the server: a cursor belongs to one project and one filter, and any other one gives CURSOR_RESET. A general list has rows of both projects. */
function answer(path) {
  const url = new URL(path, "http://localhost"), kind = kindOf(url), id = names.get(/p1_[0-9a-f]+/.exec(path)?.[0]) ?? null, name = row => id ?? (row % 2 ? project : otherProject);
  if (!kind) return new Response('{"error":{"code":"NOT_FOUND"}}', {status: 404, headers: {"content-type": "application/json"}});
  const ids = url.searchParams.get("ids")?.split(",");
  if (ids) return okJson(makers.tickets(ids.map(one => Number(one.slice(2))), id, null, name));
  const scope = Buffer.from(`${url.pathname}|${id}|${url.searchParams.get("filter")}`).toString("base64url"), [given, page = "0"] = (url.searchParams.get("cursor") ?? "").split("-page");
  if (given && given !== scope) return new Response('{"error":{"code":"CURSOR_RESET"}}', {status: 409, headers: {"content-type": "application/json"}});
  const first = Number(page) * perPage + 1, more = Number(page) + 1 < pages ? `${scope}-page${Number(page) + 1}` : null;
  return okJson(makers[kind](Array.from({length: perPage}, (_, at) => first + at), id, more, name));
}

const place = (surface, id = null, tab = "tickets") => ({surface, project: id, tab});
const moves = {
  "Tickets of another project": {kind: "tickets", from: place("project", project), to: place("project", otherProject), only: otherProject},
  "from All Tickets to a project": {kind: "tickets", from: place("all"), to: place("project", otherProject), only: otherProject},
  "from a project to All Tickets": {kind: "tickets", from: place("project", project), to: place("all"), only: null},
  "Epics of another project": {kind: "epics", from: place("project", project, "epics"), to: place("project", otherProject, "epics"), only: otherProject},
  "Media review of another project": {kind: "media", from: place("project", project, "media"), to: place("project", otherProject, "media"), only: otherProject},
  "another filter of the same project": {kind: "tickets", from: place("project", otherProject), to: {status: "queued"}, only: otherProject},
  "Needs You of another project": {kind: "inbox", from: {inbox: project}, to: {inbox: otherProject}, only: otherProject},
};
const change = fields => `event: change\nid: c-1\ndata: ${JSON.stringify(fields)}\n\n`;
const events = {
  "a background read": ({workspace}) => workspace.recheck(),
  "a background read of a list that is scrolled down": ({app, workspace}) => { app.main.viewportOverride = {...app.main.viewportOverride, scrollTop: 600}; workspace.recheck(); },
  "a live change of a new ticket": ({send}) => send(change({project_id: otherProject, projection: "tickets", tickets: [{id: "t-99", revision: "2"}]})),
  "a live change of a ticket on the screen": ({send}) => send(change({project_id: otherProject, projection: "tickets", tickets: [{id: "t-2", revision: "2"}]})),
  "a live change of a ticket of the project before": ({send}) => send(change({project_id: project, projection: "tickets", tickets: [{id: "t-3", revision: "2"}]})),
  "a live change of the project before": ({send}) => send(change({project_id: project, projection: "tickets"})),
  "a wish for more rows": ({app}) => { void app.loadMore(true); },
};
const rowsOf = ({needsYou, page}) => (needsYou ? needsYou.list.rows : page?.kind === "tickets" ? page.data.tickets_page.units.map(unit => unit.ticket) : page?.data.rows ?? []);

for (const [move, {kind, from, to, only}] of Object.entries(moves)) for (const [event, interrupt] of Object.entries(events)) {
  test(`${move}, with ${event} in between`, {skip}, async t => {
    let held = null;
    const live = makeLiveHarness(t, async path => {
      const reqKind = kindOf(new URL(path, "http://localhost"));
      if (kind === "inbox" && reqKind === "tickets") return okJson({schema_version: 1, tickets_page: {project_id: null, has_more: false, next_cursor: null, facets: emptyFacets, units: [], counts: {scoped: "0", matched: "0", categories: []}}});
      if (held && reqKind === kind) await new Promise(done => { held.push(done); });
      return answer(path);
    }), {app, workspace} = live;
    app.main.viewportOverride = {scrollTop: 0, height: 100, rowHeight: 46, overscan: 0, threshold: 1000};
    const visit = async one => {
      if ("inbox" in one) return app.filterInbox({status: "open", project: one.inbox, text: ""});
      return "status" in one ? app.filter({...app.state.filters, ...one}) : app.go(one);
    };
    try {
      if ("inbox" in from) app.state.surface = "inbox";
      await workspace.bootstrap(true);
      await visit(from);
      await app.loadMore(true);
      await app.loadMore(true);
      assert.equal(rowsOf(app.main).length, pages * perPage, "all pages of the first place are loaded");
      held = [];
      const opened = visit(to);
      await waitFor(() => held.length === 1);
      interrupt(live);
      for (let turn = 0; turn < 20; turn += 1) await new Promise(done => setImmediate(done));
      const waiting = held;
      held = null;
      waiting.forEach(done => done());
      await opened;
      await waitFor(() => workspace.frontier.pending === null && !app.main.loadingMore);
      for (let turn = 0; turn < 20; turn += 1) await new Promise(done => setTimeout(done, 1));
      const rows = rowsOf(app.main), wrong = rows.filter(row => only && row.project_id !== only);
      assert.deepEqual(wrong.map(row => row.title), [], `${wrong.length} of ${rows.length} rows belong to another project`);
      const filters = kind === "tickets" ? app.main.page.loadedPaths.map(path => new URL(path, "http://localhost").searchParams.get("filter")) : [];
      assert.deepEqual(filters.filter(filter => filter !== encodeFilter(app.state.filters)), [], "pages of the filter before");
      assert.ok(rows.length >= perPage, `${rows.length} rows`);
      if (only) assert.ok(!ui.list.textContent.includes(`${project} `), "the screen shows the project before");
      else assert.deepEqual([...new Set(rows.map(row => row.project_id))].sort(), [project, otherProject].sort());
    } finally { workspace.stop(); app.main.clear(); }
  });
}

/** An app with three loaded pages of a place. `hold()` keeps the replies of a kind of list back and gives them free with its result. */
async function opened(t, from) {
  let held = null, kept = null;
  const live = makeLiveHarness(t, async path => {
    if (held && kindOf(new URL(path, "http://localhost")) === kept) await new Promise(done => { held.push(done); });
    return answer(path);
  });
  t.after(() => live.workspace.stop());
  live.app.main.viewportOverride = {scrollTop: 0, height: 100, rowHeight: 46, overscan: 0, threshold: 1000};
  await live.workspace.bootstrap(true);
  await live.app.go(from);
  await live.app.loadMore(true);
  await live.app.loadMore(true);
  const hold = kind => {
    [held, kept] = [[], kind];
    return () => { const waiting = held; held = null; waiting.forEach(done => done()); };
  };
  return {...live, hold};
}

for (const [kind, tab] of [["tickets", "tickets"], ["epics", "epics"], ["media", "media"]]) {
  test(`${kind} of the same project and tab keep their loaded pages after a background read`, {skip}, async t => {
    const {app, calls, workspace} = await opened(t, place("project", project, tab)), before = rowsOf(app.main).map(row => row.id), reads = calls.length;
    workspace.recheck();
    await waitFor(() => calls.slice(reads).some(path => kindOf(new URL(path, "http://localhost")) === kind) && !app.main.lane.busy);
    assert.equal(before.length, pages * perPage);
    assert.deepEqual(rowsOf(app.main).map(row => row.id), before);
  });
}

test("a row of the list before opens as what it is, also while another place is being read", {skip}, async t => {
  const {app, hold} = await opened(t, place("project", project, "media")), [row] = rowsOf(app.main), free = hold("tickets");
  const going = app.go(place("project", project));
  await app.select(row, {dataset: {key: "row"}});
  assert.deepEqual([app.detail.view.kind, app.detail.view.title], ["request", row.title]);
  free();
  await going;
  assert.deepEqual([...new Set(rowsOf(app.main).map(one => one.key.slice(0, 3)))], ["FC-"], "the tickets came");
});

test("a busy server says that it shows earlier data only when it does", {skip}, async t => {
  let isBusy = false;
  const {app, workspace} = makeLiveHarness(t, async path => (isBusy ? new Response("", {status: 503}) : answer(path)));
  t.after(() => workspace.stop());
  await workspace.bootstrap(true);
  await app.go(place("project", project));
  isBusy = true;
  workspace.recheck();
  await waitFor(() => /unavailable/.test(ui.status.textContent));
  assert.match(ui.status.textContent, /Showing earlier data; retrying\./);
  assert.match(ui.list.textContent, /project\.facets t1/);
  await app.go(place("project", otherProject));
  assert.equal(ui.list.textContent, "Checklist is temporarily unavailable. Retrying…");
  assert.equal(ui.status.textContent, "Checklist is temporarily unavailable. Retrying…");
});
