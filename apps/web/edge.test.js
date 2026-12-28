import assert from "node:assert/strict";
import {test} from "node:test";
import {defaultFilters, paths, projectSelector} from "./routes.js";
import {ticketReads} from "./ticket-routes.js";
import {passesEdge} from "./testing/edge.js";

/* CL-877: the page read the Media review list with a query name that the web edge did not know. The edge answered 404 by itself, so the page
 * never showed a review, and every test passed because none had an edge. */
const filters = {...defaultFilters(), text: "two words & more", assignee: "Robin", status: "done", tag: "t", epic: '["p","e"]', triage: '["p","g"]', archived: true};
const inbox = {project: "project.one", status: "snoozed", text: "ä"};
const cursor = "A".repeat(59), id = "project.dotted/v1";

const reads = {
  allTickets: [paths.allTickets(filters, cursor, {facets: "none"}), paths.allTickets(defaultFilters(), null)],
  tickets: [paths.tickets(id, filters, cursor, {facets: "none"}), paths.tickets(id, defaultFilters(), null)],
  ticketDelta: [paths.ticketDelta(id, ["a", "b"], filters)],
  allTicketDelta: [paths.allTicketDelta(["a", "b"], filters)],
  triages: [paths.triages(id, null), paths.triages(id, cursor)],
  triage: [paths.triage(id, "g", null), paths.triage(id, "g", cursor)],
  epics: [paths.epics(id, null), paths.epics(id, cursor)],
  project: [paths.project(id)],
  projectInfo: [paths.projectInfo(id)],
  policy: [paths.policy(id)],
  taxonomy: [paths.taxonomy(id)],
  ticket: [paths.ticket(id, "task one")],
  section: ["attempts", "review", "relations", "attachments"].flatMap(name => [paths.section(id, "t", name, null), paths.section(id, "t", name, cursor)]),
  history: [paths.history(id, "t", null), paths.history(id, "t", cursor)],
  inbox: [paths.inbox({}, null), paths.inbox(inbox, cursor)],
  mediaReviews: [paths.mediaReviews(id, null), paths.mediaReviews(id, cursor)],
  request: [paths.request(id, "é")],
  roster: [paths.roster(null), paths.roster(cursor)],
  agents: [paths.agents(id, "m", null), paths.agents(id, "m", cursor)],
  received: [paths.received(id, "s", null), paths.received(id, "s", cursor)],
  message: [paths.message(id, "s", "m")],
  activity: [paths.activity({}), paths.activity({project_id: id, text: "done", limit: 25, cursor})],
  overview: [
    paths.overview({surface: "overview"}),
    paths.overview({surface: "overview", project_id: id, since: "2026-12-26T00:00:00Z"}),
    paths.overview({surface: "completed_since", project_id: id, since: "2026-12-26T00:00:00.123Z", limit: 20}),
    paths.overview({surface: "needs_pickup", limit: 5, cursor}),
  ],
  overviewSummary: [paths.overviewSummary({}), paths.overviewSummary({project_id: id, text: "help", limit: 25, cursor})],
  integrations: [paths.integrations(null), paths.integrations(cursor), paths.integrations("cHJvai0xfGxpbmstMQ", 25)],
};

test("the web edge lets every read of the page through", () => {
  assert.deepEqual(Object.keys(reads).sort(), Object.keys(paths).sort(), "a new read of the page needs its line here and its rule in the edge");
  for (const path of [...Object.values(reads).flat(), "/v1/web/session", "/v1/projects", "/v1/workspace/bootstrap", "/v1/events", `/v1/events?cursor=${cursor}`]) {
    assert.ok(passesEdge(path), path);
  }
});

test("the web edge refuses a query name that it does not know", () => {
  for (const path of ["/v1/workspace?surface=requests&owner_inbox_kind=approval", "/v1/workspace?surface=tickets", "/v1/tickets?project_id=bad",
    `/v1/projects/${projectSelector(id)}/policy?limit=5`, "/v1/unknown"]) assert.equal(passesEdge(path), false, path);
});

test("the web edge allows Needs You detail more=1 and paged answer, file and recipient reads and refuses invalid variants", () => {
  const root = "/v1/projects/p1_61/requests/first%20question";
  for (const suffix of ["", "?more=1", "/answers", "/answers?cursor=x&limit=10", "/files?kind=submitted",
    "/files?limit=50&kind=earlier_review&cursor=x", "/files?cursor=y&kind=earlier_request", "/recipients?answer=a",
    "/recipients?limit=1&cursor=abc&answer=a%20b"]) {
    assert.ok(passesEdge(root + suffix), root + suffix);
  }
  for (const suffix of ["?more=0", "?more=1&more=1", "/files", "/files?kind=earlier", "/answers?limit=51",
    "/answers?unknown=x", "/answers?cursor=x&cursor=y", "/files?kind=submitted&kind=submitted", "/recipients",
    "/recipients?answer=", "/recipients?answer=x&answer=y", "/recipients?answer=x&limit=1&limit=2",
    "/recipients?answer=x&kind=submitted", "/answers?more=1", "/answer"]) {
    assert.equal(passesEdge(root + suffix), false, root + suffix);
  }
});

test("the web edge allows GET /v1/integrations with limit and cursor only and refuses setup, check, webhook and mutation routes", () => {
  for (const ok of ["/v1/integrations", "/v1/integrations?limit=25", "/v1/integrations?limit=50",
    `/v1/integrations?cursor=${cursor}`, "/v1/integrations?limit=50&cursor=cHJvai0xfGxpbmstMQ"]) {
    assert.ok(passesEdge(ok), ok);
  }
  for (const no of [
    "/v1/integrations?limit=0", "/v1/integrations?limit=51", "/v1/integrations?limit=50&cursor=proj-1%7Clink-1",
    "/v1/integrations?project_id=p1_61",
    "/v1/integrations?provider_id=github", "/v1/integrations?limit=10&limit=20",
    "/v1/integrations/credentials/stage", "/v1/integrations/webhooks/gitea/link-1",
    "/v1/queries/integration_providers", "/v1/queries/integration_list", "/v1/queries/integration_status",
    "/v1/queries/integration_scopes_list", "/v1/queries/integration_link_preview",
    "/v1/commands/integration_connect", "/v1/commands/integration_disconnect",
    "/v1/commands/integration_link_create", "/v1/commands/integration_links_resume",
    "/v1/commands/integration_check_start", "/v1/commands/integration_settings_save",
  ]) {
    assert.equal(passesEdge(no), false, no);
  }
});

const encodeJsonOfBytes = bytes => Buffer.from(`{"a":"${"x".repeat(bytes - 8)}"}`).toString("base64url");

test("the web edge allows the seven Media review read routes and enforces filter and match boundaries", () => {
  const p = `/v1/projects/${projectSelector(id)}/media`;
  const rid = "0b9f3c1e-7a52-4a1f-9a55-2f0c7d1e8b11";
  const view = "eyJoYXNfbm90ZSI6dHJ1ZX0"; // {"has_note":true}
  const fOk = encodeJsonOfBytes(8192), fBig = encodeJsonOfBytes(8193);
  const mOk = encodeJsonOfBytes(2048), mBig = encodeJsonOfBytes(2049);
  assert.equal(fOk.length, 10923);
  assert.equal(fBig.length, 10924);
  assert.equal(mOk.length, 2731);
  assert.equal(mBig.length, 2732);
  const yes = [
    `${p}/types`, `${p}/types?limit=50&cursor=AbC_-9`,
    `${p}/rounds?state=live&limit=50`, `${p}/rounds?type_id=${rid}&state=earlier&limit=50&cursor=x`,
    `${p}/rounds/${rid}`, `${p}/rounds/${rid}?tickets=AbC_-9`, `${p}/rounds/${rid}?directions=x`,
    `${p}/rounds/${rid}/items`, `${p}/rounds/${rid}/items?limit=50`, `${p}/rounds/${rid}/items?filter=e30&limit=50`,
    `${p}/rounds/${rid}/items?filter=${view}`, `${p}/rounds/${rid}/items?filter=${fOk}`,
    `${p}/rounds/${rid}/items?limit=50&filter=${fOk}&cursor=${cursor}`,
    `${p}/rounds/${rid}/counts`, `${p}/rounds/${rid}/counts?item_id=${rid}`, `${p}/rounds/${rid}/counts?filter=e30&item_id=${rid}`,
    `${p}/rounds/${rid}/counts?filter=${view}&item_id=%C3%A9`,
    `${p}/rounds/${rid}/counts?filter=${fOk}`, `${p}/rounds/${rid}/counts?item_id=${rid}&filter=${fOk}`,
    `${p}/rounds/${rid}/items/${rid}`, `${p}/rounds/${rid}/items/${rid}/examples`,
    `${p}/rounds/${rid}/items/${rid}/examples?limit=4`, `${p}/rounds/${rid}/items/${rid}/examples?match=WyJjaGFyYWN0ZXIiXQ&limit=4`,
    `${p}/rounds/${rid}/items/${rid}/examples?match=${mOk}`, `${p}/rounds/${rid}/items/${rid}/examples?limit=4&match=${mOk}`,
  ];
  for (const path of yes) assert.ok(passesEdge(path), path);
  const no = [
    `${p}`, `${p}/types?project=1`, `${p}/rounds?state=all`, `${p}/rounds?offset=100`,
    `${p}/rounds/${rid}/items?list=x`, `${p}/rounds/${rid}/items/${rid}/decide`, `${p}/rounds/${rid}/items/${rid}?limit=5`,
    "/v1/projects/lan/media/types", "/v1/queries/media_item_page", `/v1/owner/web${p}/types`,
    `${p}/rounds//items`, `${p}/rounds/a%2Fb`, `${p}/rounds/${rid}/items/${rid}/examples?match=a,b`,
    `${p}/rounds/${rid}?limit=5`, `${p}/rounds/${rid}?cursor=x`,
    `${p}/rounds/${rid}?directions=a&tickets=b`, `${p}/rounds/${rid}?tickets=a&tickets=b`,
    `${p}/rounds/${rid}/items?filter=${fBig}`, `${p}/rounds/${rid}/items?limit=50&filter=${fBig}&cursor=${cursor}`,
    `${p}/rounds/${rid}/items?filter=e30&filter=e30`, `${p}/rounds/${rid}/items?filter=e30&limit=50&filter=${fBig}`,
    `${p}/rounds/${rid}/counts?filter=${fBig}`, `${p}/rounds/${rid}/counts?item_id=${rid}&filter=${fBig}`,
    `${p}/rounds/${rid}/counts?item_id=a;b&filter=e30`, `${p}/rounds/${rid}/counts?filter=e30&filter=e30`,
    `${p}/rounds/${rid}/items/${rid}/examples?match=${mBig}`, `${p}/rounds/${rid}/items/${rid}/examples?limit=4&match=${mBig}`,
    `${p}/rounds/${rid}/items/${rid}/examples?match=e30&match=e30`,
    `${p}/rounds/${rid}/items?filter=A`, `${p}/rounds/${rid}/items?filter=AB`, `${p}/rounds/${rid}/items?filter=AAB`,
    `${p}/rounds/${rid}/items?filter=e30=`, `${p}/rounds/${rid}/items/${rid}/examples?match=AB`,
    `${p}/rounds/${rid}/items?filter=${"A".repeat(16385)}`,
  ];
  for (const path of no) assert.equal(passesEdge(path), false, path);
});

test("the web edge enforces printable-ASCII targets and the 16,384-byte octet ceiling", () => {
  const prefix = "/v1/projects/p1_61/media/rounds/x/counts?item_id=";
  assert.ok(passesEdge(prefix + "a".repeat(16384 - prefix.length)));
  assert.ok(passesEdge(`${prefix}%C3%A9`));
  const rawUtf8OfBytes = target => {
    const rest = target - prefix.length;
    const s = prefix + "é".repeat(Math.floor(rest / 2)) + "a".repeat(rest % 2);
    assert.equal(Buffer.byteLength(s, "utf8"), target);
    return s;
  };
  for (const bad of [
    prefix + "a".repeat(16385 - prefix.length),
    `${prefix}é`,
    `${prefix}a b`,
    rawUtf8OfBytes(16385),
    rawUtf8OfBytes(16649),
  ]) {
    assert.equal(passesEdge(bad), false, `len=${Buffer.byteLength(bad, "utf8")}`);
  }
});

test("the web edge allows every CL-864 T0 shared ticket read and refuses malformed or duplicate queries", () => {
  const p = `/v1/projects/${projectSelector(id)}`;
  const ok = [
    ticketReads.projects({archived: true}), ticketReads.projects({cursor}), ticketReads.projects({archived: true, cursor}),
    ticketReads.projectMore(id), ticketReads.triages(id, {state: "past", text: "pass 42"}, cursor),
    ticketReads.triages(id, {state: "past"}), ticketReads.triages(id, {triageId: "g1"}, cursor),
    ticketReads.epics(id, {epicId: "e1", text: "shared", archived: true}, cursor), ticketReads.epics(id, {archived: false}),
    ticketReads.history(id, {taskId: "t1"}, cursor), ticketReads.history(id, {triageId: "g1"}),
    ticketReads.attachmentsMore(id, "task one", cursor), ticketReads.triageStays(id, "g1", {state: "current"}, cursor),
    ticketReads.triageStays(id, "g1", {state: "past"}), ticketReads.triageBatches(id, "g1", cursor),
    ticketReads.batchDetail(id, "b1"), ticketReads.batchDetail(id, "b1", cursor),
    ticketReads.ticketRequests(id, "t1", cursor), ticketReads.ticketHealth(id, "t1"),
    ticketReads.earlierFiles(id, "t1", cursor), ticketReads.ticketSources(id, "t1", cursor),
    ticketReads.submissions(id, "t1", cursor), ticketReads.submissionDetail(id, "t1", "sub 1"),
    ticketReads.note(id, "msg 1"), ticketReads.noteDeliveries(id, "msg 1", cursor),
  ];
  for (const path of ok) assert.ok(passesEdge(path), path);
  const bad = [
    "/v1/projects?state=active", "/v1/projects?limit=10", "/v1/projects?state=archived&state=archived",
    "/v1/projects?cursor=a&cursor=b", `${p}?more=0`, `${p}?more=1&more=1`, `${p}/policy?more=1`,
    `${p}/triages?state=unknown`, `${p}/triages?state=past&state=past`, `${p}/epics?archived=yes`,
    `${p}/history?task_id=t1&triage_id=g1`, `${p}/history?task_id=t1&kind=other`,
    `${p}/tickets/t1/attachments?more=0`, `${p}/tickets/t1/attachments?more=1&limit=51`, `${p}/tickets/t1/attempts?more=1`,
    `${p}/triages/g1/stays?state=all`, `${p}/triages/g1/stays?limit=51`, `${p}/triages/g1/batches?limit=51`,
    `${p}/triages/g1`, `${p}/batches/b1?limit=10`, `${p}/batches/b1?cursor=x`, `${p}/batches/b1?members=a&members=b`,
    `${p}/tickets/t1/requests?limit=51`, `${p}/tickets/t1/health?limit=1`, `${p}/tickets/t1/submissions/s1?limit=1`,
    `${p}/messages/m1?limit=1`, `${p}/messages/m1/deliveries?limit=51`, `${p}/messages/m1/deliveries?cursor=a&cursor=b`,
  ];
  for (const path of bad) assert.equal(passesEdge(path), false, path);
});

test("the web edge refuses a doubled name on every read, and values that no page sends (CL-992)", () => {
  const p = `/v1/projects/${projectSelector(id)}`, doubled = [];
  for (const path of Object.values(reads).flat()) for (const pair of path.split("?")[1]?.split("&") ?? []) doubled.push(`${path}&${pair}`);
  assert.ok(doubled.length > 80);
  for (const path of [...doubled, `${p}/triages?state=current`, `${p}/triages?state=all`, `${p}/history?task_id=t1&kind=message`, `${p}/media/rounds?state=draft`,
    "/v1/agents/roster?include_quiet=false", "/v1/agents?project_id=p1_61&include_ended=false"]) assert.equal(passesEdge(path), false, path);
});
