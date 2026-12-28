import assert from "node:assert/strict";
import {test} from "node:test";
import {backgroundPages, deadlineMilliseconds} from "./loader.js";
import {emptyFacets, makeLiveHarness, makeTicket, okJson, otherProject, project, skip, ui, waitFor} from "./testing/facets-fixture.js";

/* CL-881: a list with several loaded pages keeps them and the owner's place when data changes, and a failed filter is read again by itself. */
const perPage = 5, code = (status, name) => new Response(JSON.stringify({error: {code: name}}), {status, headers: {"content-type": "application/json"}});

/** A list on the server. As on the real one, a cursor belongs to the state of the data: after any change every older cursor gives CURSOR_RESET. */
class List {
  state = 1;
  asked = [];
  status = null;
  /** Runs before each answer, with the number of the page. */
  before = () => {};
  constructor(kind, count) { Object.assign(this, {kind, ids: Array.from({length: count}, (_, at) => at + 1)}); }
  change(edit) { this.ids = edit(this.ids); this.state += 1; }

  answer(path) {
    const url = new URL(path, "http://localhost"), given = url.searchParams.get("cursor"), page = Number(given?.split("-").at(-1) ?? 0);
    this.asked.push(page);
    this.before(page);
    if (this.status) return code(this.status, "NOT_FOUND");
    if (given && given !== `s${this.state}-${page}`) return code(409, "CURSOR_RESET");
    const ids = this.ids.slice(page * perPage, (page + 1) * perPage), more = (page + 1) * perPage < this.ids.length ? `s${this.state}-${page + 1}` : null, count = String(this.ids.length);
    if (this.kind === "tickets") {
      return okJson({schema_version: 1, tickets_page: {project_id: project, has_more: Boolean(more), next_cursor: more, facets: emptyFacets, units: ids.map(id => ({kind: "ticket", ticket: makeTicket(id, {epic_id: null})})),
        counts: {scoped: count, matched: count, categories: [{category: "queued", count}]}}});
    }
    return okJson({schema_version: 1, project_id: project, parent_id: null, has_more: Boolean(more), next_cursor: more, rows: ids.map(id => ({id: `e${id}`, project_id: project, key: `E${id}`, title: `Epic ${id}`,
      summary: "", revision: "1", archived: false, status: "active", ticket_count: "1"}))});
  }
}

const kindOf = path => new URL(path, "http://localhost").pathname.split("/").at(-1);
const shown = ({page}) => (page.kind === "tickets" ? page.data.tickets_page.units.map(unit => Number(unit.ticket.id.slice(2))) : page.data.rows.map(row => Number(row.id.slice(1))));
const settled = async ({app, workspace}) => { await waitFor(() => !app.main.lane.busy && workspace.frontier.pending === null); for (let turn = 0; turn < 5; turn += 1) await new Promise(done => setTimeout(done, 1)); };

/** `loaded` pages of a list of `count` rows. */
async function scrolled(t, kind, {count = 40, loaded = 6} = {}) {
  const list = new List(kind, count), start = new List("tickets", 1), live = makeLiveHarness(t, async path => (kindOf(path) === kind ? list.answer(path) : kindOf(path) === "tickets" ? start.answer(path) : code(404, "NOT_FOUND"))), {app, workspace} = live;
  t.after(() => workspace.stop());
  app.main.viewportOverride = {scrollTop: 0, height: 92, rowHeight: 46, overscan: 0, threshold: 1e6};
  await workspace.bootstrap(true);
  await app.go({surface: "project", project, tab: kind});
  while (app.main.page.pagesLoaded < loaded) assert.ok(await app.loadMore(true));
  list.asked.length = 0;
  return {...live, list};
}

for (const kind of ["tickets", "epics"]) {
  test(`${kind}: all loaded pages stay when rows come and go`, {skip}, async t => {
    const live = await scrolled(t, kind), {app, workspace, list} = live;
    list.change(ids => [101, ...ids.filter(id => id !== 3 && id !== 18)]);
    workspace.recheck();
    await settled(live);
    assert.deepEqual(shown(app.main), list.ids.slice(0, 30));
    assert.equal(app.main.page.pagesLoaded, 6);
    assert.ok(await app.loadMore(true), "the next page still comes");
    assert.deepEqual(shown(app.main), list.ids.slice(0, 35));
  });

  test(`${kind}: without a change one page tells that all are current`, {skip}, async t => {
    const live = await scrolled(t, kind), {app, workspace, list} = live;
    workspace.recheck();
    await settled(live);
    assert.deepEqual(shown(app.main), list.ids.slice(0, 30));
    assert.deepEqual(list.asked, [0]);
  });

  test(`${kind}: a list that got shorter ends where it ends now`, {skip}, async t => {
    const live = await scrolled(t, kind), {app, workspace, list} = live;
    list.change(ids => ids.slice(0, 12));
    workspace.recheck();
    await settled(live);
    assert.deepEqual([shown(app.main), app.main.next], [list.ids, null]);
  });
}

test("a visible ticket tail continues from the held refresh after Show or focus release", {skip}, async t => {
  const live = await scrolled(t, "tickets", {count: 20, loaded: 1});
  const {app, workspace, list} = live;
  const pane = app.main;
  for (const show of [true, false]) {
    const before = shown(pane);
    pane.held.setReason("focus", true);
    list.change(ids => [ids.length + 1, ...ids]);
    workspace.recheck();
    await settled(live);
    assert.equal(pane.held.hasPending, true);
    assert.equal(await app.loadMore(), false);
    assert.deepEqual(shown(pane), before);
    if (show) pane.flushHeld();
    pane.held.setReason("focus", false);
    await waitFor(() => shown(pane).length === before.length + perPage);
    assert.deepEqual(shown(pane), list.ids.slice(0, before.length + perPage));
    assert.equal(pane.wantsMore, false);
  }
});

test("a change while the owner scrolls for more keeps the place too", {skip}, async t => {
  const {app, list} = await scrolled(t, "epics");
  list.change(ids => ids.filter(id => id !== 2));
  assert.ok(await app.loadMore(true));
  assert.deepEqual(shown(app.main), list.ids.slice(0, 35));
});

test("a list that changes during each read keeps its rows, and the reads stay bounded", {skip}, async t => {
  const live = await scrolled(t, "epics"), {app, workspace, list} = live;
  let next = 200;
  list.before = page => { if (page === 2) list.change(ids => [...ids, next += 1]); };
  list.change(ids => ids.filter(id => id !== 1));
  workspace.recheck();
  await settled(live);
  const rows = shown(app.main);
  assert.ok(list.asked.length <= 10, `${list.asked.length} pages asked`);
  assert.equal(new Set(rows).size, rows.length, "no row twice");
  assert.ok(!rows.includes(1), "a row that left the list is gone");
  for (const id of [2, 10, 20, 29, 30]) assert.ok(rows.includes(id), `row ${id} is still there`);
});

test("a background read of a very long list asks for a bounded number of pages and keeps the rest", {skip}, async t => {
  const live = await scrolled(t, "epics", {count: 250, loaded: 40}), {app, workspace, list} = live;
  list.change(ids => ids.filter(id => id !== 7));
  workspace.recheck();
  await settled(live);
  assert.equal(backgroundPages, 30, "docs/server/web-client.md has this number");
  assert.ok(list.asked.length <= backgroundPages && list.asked.length > 25, `${list.asked.length} pages asked`);
  assert.deepEqual(shown(app.main), list.ids.slice(0, 199));
  await complete(live, 40);
  assert.deepEqual([shown(app.main), app.main.page.olderFrom], [list.ids.slice(0, 200), null], "the rest comes in the next part");
});

/** Each answer of the list takes `ms` on the clock of the page. The test itself does not wait. */
function slowly(t, list, ms) {
  const clock = performance.now.bind(performance);
  let late = 0;
  t.mock.method(performance, "now", () => clock() + late);
  list.before = () => { late += ms; };
}

const complete = ({app, workspace}, count) => waitFor(() => !app.main.lane.busy && !app.main.moreLane.busy && workspace.frontier.pending === null && app.main.page.olderFrom === null && app.main.page.pagesLoaded >= count, 900);

test("a slow server: a row that left a late page goes, because the next part goes on where the last one ended", {skip}, async t => {
  const live = await scrolled(t, "epics", {count: 90, loaded: 12}), {app, workspace, list} = live;
  slowly(t, list, 1_000);
  list.change(ids => ids.filter(id => id !== 53));
  workspace.recheck();
  await waitFor(() => app.main.page.olderFrom !== null);
  assert.ok(list.asked.length * 1_000 < deadlineMilliseconds, `${list.asked.length} pages asked`);
  assert.ok(shown(app.main).includes(53), "its page was not read yet");
  assert.equal(ui.status.textContent, "The last rows can be older. Reading them again…");
  await complete(live, 12);
  assert.deepEqual(shown(app.main), list.ids.slice(0, 60));
  assert.equal(ui.status.textContent, "");
  assert.deepEqual(list.asked, Array.from({length: 12}, (_, at) => at), "each page once");
});

for (const [what, notify] of [["after a change that the page knows", true], ["after a change that it does not know yet", false]]) {
  test(`a slow server: one press for more brings the next page, ${what}`, {skip}, async t => {
    const live = await scrolled(t, "epics", {count: 90, loaded: 12}), {app, workspace, list} = live;
    slowly(t, list, 1_400);
    list.change(ids => [500, ...ids.filter(id => id !== 53)]);
    if (notify) { workspace.recheck(); await waitFor(() => app.main.page.olderFrom !== null); }
    void app.loadMore(true);
    await complete(live, 13);
    assert.deepEqual(shown(app.main), list.ids.slice(0, 65));
    assert.ok(list.asked.length <= 20, `${list.asked.length} pages asked`);
  });
}

test("a wish for more ends with the list", {skip}, async t => {
  const live = await scrolled(t, "epics", {count: 65, loaded: 12}), {app, workspace, list} = live;
  slowly(t, list, 1_400);
  list.change(ids => ids.slice(0, 58));
  workspace.recheck();
  await waitFor(() => app.main.page.olderFrom !== null);
  assert.equal(await app.loadMore(), false, "it waits for the older rows");
  await complete(live, 12);
  assert.deepEqual([shown(app.main), app.main.next, app.main.wantsMore, ui.pagerStatus.textContent], [list.ids, null, false, ""]);
});

test("a page in the middle that keeps failing costs one request at a time, and what was read before it stays", {skip}, async t => {
  const live = await scrolled(t, "epics", {count: 90, loaded: 12}), {app, workspace, list} = live;
  let failures = 0;
  list.before = page => { list.status = page === 7 && failures < 2 ? 503 : null; failures += list.status ? 1 : 0; };
  list.change(ids => ids.filter(id => id !== 3 && id !== 53));
  workspace.recheck();
  await waitFor(() => app.main.page.olderFrom === 7);
  assert.ok(!shown(app.main).includes(3) && shown(app.main).includes(53));
  await complete(live, 12);
  assert.deepEqual(shown(app.main), list.ids.slice(0, 60));
  assert.deepEqual(list.asked, [0, 1, 2, 3, 4, 5, 6, 7, 7, 7, 8, 9, 10, 11]);
});

test("a project whose tickets may not be read never gets the list of the place before", {skip}, async t => {
  const live = await scrolled(t, "epics"), {app, workspace, list} = live, words = () => ui.list.textContent;
  app.state.projects = app.state.projects.map(one => (one.id === otherProject ? {...one, tickets_readable: false} : one));
  let asked = null;
  list.change(ids => ids.filter(id => id !== 18));
  list.before = () => { asked ??= app.main.lane.busy; };
  workspace.recheck();
  await waitFor(() => asked);
  await app.go({surface: "project", project: otherProject, tab: "tickets"});
  const said = words();
  assert.doesNotMatch(said, /Epic 1/);
  for (let turn = 0; turn < 20; turn += 1) await new Promise(done => setTimeout(done, 5));
  assert.deepEqual([words(), ui.mainHeading.textContent.includes("Other"), app.main.page], [said, true, null]);
});

test("a hidden tab leaves a long list until it is shown again", {skip}, async t => {
  const live = await scrolled(t, "epics"), {app, workspace, list, send} = live;
  t.after(() => { delete document.hidden; });
  document.hidden = true;
  list.change(ids => ids.filter(id => id !== 18));
  send(`event: change\nid: c-1\ndata: ${JSON.stringify({project_id: project, projection: "epics"})}\n\n`);
  await waitFor(() => workspace.frontier.applied === "c-1");
  assert.deepEqual([list.asked, shown(app.main).includes(18)], [[], true]);
  document.hidden = false;
  workspace.recheck();
  await complete(live, 6);
  assert.deepEqual(shown(app.main), list.ids.slice(0, 30));
});

for (const status of [404, 503]) {
  test(`a new filter whose first read gives ${status} is read again by itself`, {skip}, async t => {
    const live = await scrolled(t, "tickets", {loaded: 1}), {app, list} = live;
    list.status = status;
    await app.filter({...app.state.filters, status: "queued"});
    assert.match(ui.status.textContent, status === 404 ? /Trying again…/ : /Retrying…/);
    list.status = null;
    await waitFor(() => app.main.page?.kind === "tickets", 300);
    assert.deepEqual(shown(app.main), list.ids.slice(0, 5));
  });
}

test("a page that comes back to a busy server reads again by itself", {skip}, async t => {
  const live = await scrolled(t, "tickets", {loaded: 1}), {app, workspace, list} = live;
  list.status = 503;
  workspace.recheck();
  await waitFor(() => /Showing earlier data; retrying/.test(ui.status.textContent));
  list.change(ids => [77, ...ids]);
  list.status = null;
  await waitFor(() => shown(app.main)[0] === 77, 300);
});

test("a place that does not try again does not say so", {skip}, async t => {
  const live = await scrolled(t, "tickets", {loaded: 1}), {app} = live;
  app.reader.json = async () => { throw new (await import("./read.js")).TemporaryReadFailure(); };
  await app.select(app.main.page.data.tickets_page.units[0].ticket, {dataset: {key: "row"}});
  assert.match(ui.detailBody.textContent, /temporarily unavailable/);
  assert.doesNotMatch(ui.detailBody.textContent, /retrying|earlier data/i);
});
