import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {loadWebCore} from "./testing/web-core.js";
import {LiveFrontier, Workspace, affects} from "./live.js";
import {Lane, applyTicketDeltas, failureText} from "./loader.js";
import {AccessRequired, ReadRefused} from "./read.js";
import {describe, paths, projectSelector, scopedKey} from "./routes.js";
import {activeAttempt, arrange, ticketSections, triageDisclosureKey} from "./tickets-view.js";

installDom();
const {App} = await import("./app.js");
const {ticketToolbar} = await import("./filters-view.js");
const {ui} = await import("./layout.js");
const {reviewRows} = await import("./detail-view.js");

const {core, skip} = await loadWebCore();

const project = "project";
const digest = "a".repeat(64);
const local = {project_id: project};
const ticketScope = {project_id: project, parent_id: "ticket"};
const page = (rows, extra = {}) => ({schema_version: 1, project_id: project, parent_id: null, rows, has_more: false, next_cursor: null, ...extra});
const wrap = data => JSON.stringify({data});
const taxon = {id: "queued", project_id: project, name: "Queued", color: "#336699", category: "queued", revision: "1", sort_order: "0", retired: false};
const ticket = {
  id: "ticket", project_id: project, key: "CL-1", title: "<b>Title</b>", revision: "9007199254740993", status_id: "queued",
  status_name: "Queued", status_category: "queued", kind: null, readiness: "ready", priority: null, epic_id: "epic",
  triage_id: "triage", planned_assignee: "planner", actual_assignee: null, tags: [], archived: false, updated_at: null, order: null,
};
const loose = {...ticket, id: "loose", key: "CL-2", triage_id: null, status_category: "active", status_name: "Active"};
const triage = {
  id: "triage", project_id: project, key: "TR-1", name: "Pass", purpose: "", revision: "1", archived: false,
  status_state: "uniform", status_name: "Queued", member_count: "1", orchestrator: {label: "Codex", provider: "codex", current: true},
};
const facets = {statuses: [taxon], tags: [], epics: [{id: "epic", project_id: project, name: "Epic"}],
  triages: [{id: "triage", project_id: project, name: "Pass"}]};
const tickets = projectId => ({schema_version: 1, tickets_page: {
  project_id: projectId, has_more: false, next_cursor: null, facets,
  units: [{kind: "triage", triage}, {kind: "ticket", ticket}, {kind: "ticket", ticket: loose}],
  counts: {scoped: "2", matched: "2", categories: [{category: "active", count: "1"}, {category: "queued", count: "1"}]},
}});
const summary = {id: "ask", project_id: project, task_id: null, revision: "1", form_revision: "1", kind: "request",
  target_id: null, round_id: null, title: "Question", status: "open", blocking: true, created_at: "2026-12-01T00:00:00Z"};
const gate = {kind: "gate", id: "gate", project_id: project, task_id: "ticket", revision: "1", gate: "review",
  manifest_id: "manifest", sha256: digest, state: "closed", verdict: "pass", verdict_id: "verdict"};
const parentGate = {id: "gate", project_id: project, task_id: "ticket", gate: "review", manifest_id: "manifest", sha256: digest};
const finding = {kind: "finding", id: "finding", project_id: project, task_id: "ticket", revision: "1", gate: "review",
  request_id: "gate", parent_gate: parentGate, manifest_id: "manifest", sha256: digest, severity: "minor", disposition: "fixed",
  text: "Fix it"};

const cases = [
  ["decodeAllTickets", tickets(null), {allowed_projects: [project]}],
  ["decodeRichTickets", tickets(project), local],
  ["decodeTriages", page([triage]), local],
  ["decodeTriages", {...page([ticket]), parent_id: "triage", triage}, {project_id: project, parent_id: "triage"}],
  ["decodeEpics", page([{id: "epic", project_id: project, key: "EP-1", title: "Epic", summary: "", revision: "1",
    status: "open", archived: false, ticket_count: "1"}]), local],
  ["decodeProjectDetail", {schema_version: 1, item: {id: project, selector: projectSelector(project), name: "Project",
    revision: "3", archived: false, brief: "Brief", pinned_decisions: [{id: "d1", text: "Decision"}], icon: null}}, local],
  ["decodePolicy", {schema_version: 1, item: {project_id: project, revision: "2", text: "Policy", rules: ["rule"],
    routing_preset: "default", allowed_providers: ["codex"], review_batch_policy: "default",
    roles: [{role: "reviewer", providers: ["codex"], preferred_provider: "codex"}]}}, local],
  ["decodeTaxonomy", {schema_version: 1, item: {project_id: project, revision: "4", statuses: [taxon],
    tags: [{...taxon, id: "tag", category: null}]}}, local],
  ["decodeTicketDetail", {schema_version: 1, item: {summary: ticket, brief: "Brief", acceptance: [{id: "a1", text: "Works"}],
    evidence: {manifest_id: "manifest", sha256: digest, acceptance_revision: "1"}}}, ticketScope],
  ["decodeTicketAttempts", page([{id: "attempt", project_id: project, task_id: "ticket", revision: "1", phase: "implementation",
    state: "active", holder: "Claude", checkpoint: "Halfway", outcome: null, parent_attempt_id: null, last_checkpoint_at: null,
    started_at: null, ended_at: null}], {parent_id: "ticket"}), ticketScope],
  ["decodeTicketReview", page([gate, finding], {parent_id: "ticket"}), ticketScope],
  ["decodeTicketRelations", page([{id: "relation", project_id: project, task_id: "ticket", revision: "1", relation: "blocks",
    source_id: "ticket", target_id: "other", target_key: "CL-2", required: true, state: "open"}], {parent_id: "ticket"}), ticketScope],
  ["decodeTicketAttachments", page([{id: "image", project_id: project, task_id: "ticket", version: "2", sha256: digest,
    media_type: "image/png", display_name: "Image", preview_available: true, availability: "available"}], {parent_id: "ticket"}), ticketScope],
  ["decodeTicketHistory", page([{id: "history", project_id: project, task_id: "ticket", kind: "message", event: "message_saved",
    actor: "owner", origin: "owner", occurred_at: "2026-12-01T00:00:00Z", text_preview: "Note", truncated: false,
    delivery_state: "queued"}], {parent_id: "ticket"}), ticketScope],
  ["decodeNeedsYou", {...page([summary], {project_id: null}), open_count: "1", snoozed_count: "0", answered_count: "0"},
    {allowed_projects: [project]}],
  ["decodeRequestDetail", {schema_version: 1, item: {summary, description: "Choose", target: null,
    fields: [{id: "f", label: "Pick", kind: "choice", required: true, multiple: false, allow_custom: false, options: [{id: "o", label: "One"}]}],
    answers: [{id: "answer", origin: "owner_verified", form_revision: "1", created_at: "2026-12-02T00:00:00Z",
      values: [{field_id: "f", text: null, choice_ids: ["o"], files: [{id: "file", display_name: "a.png", size: "10", sha256: digest}]}]}]}},
  {project_id: project, parent_id: "ask"}],
  ["decodeRequestAnswers", {...page([{id: "answer", origin: "owner_verified", form_revision: "1", created_at: "2026-12-02T00:00:00Z", action: "answered", complete: true,
    explanation: null, form: "kept", recipients: [{place: "1", name: "Painter", state: "queued"}], recipient_total: "4",
    values: [{field_id: "f", text: null, choice_ids: ["o"], files: [], result: null, custom_text: null}]}], {parent_id: "ask"}),
    forms: [{revision: "1", fields: [{id: "f", label: "Pick", kind: "choice", required: true, multiple: false, allow_custom: false, options: [{id: "o", label: "One"}]}]}], withheld: []},
  {project_id: project, parent_id: "ask"}],
  ["decodeRequestFiles", {...page([{attachment_id: "file", task_id: "ticket", name: "a.png", version: "1", sha256: digest, size: "10", media_type: "image/png", kept: true, form_revision: null,
    recorded_at: null}], {parent_id: "ask"}), kind: "submitted"}, {project_id: project, parent_id: "ask", kind: "submitted"}],
  ["decodeRequestRecipients", {...page([{place: "1", name: null, state: "queued"}], {parent_id: "ask"}), request_id: "ask", answer_id: "answer", withheld: ["recipients"]},
    {project_id: project, parent_id: "ask", answer_id: "answer"}],
  ["decodeAgentsRoster", page([{project_id: project, id: "machine", label: "Mac", session_count: "1"}], {project_id: null}),
    {allowed_projects: [project]}],
  ["decodeAgents", page([{id: "agent", project_id: project, machine_id: "machine", label: "Claude", provider: "claude",
    lifecycle: "active", role: "implementer", observation: "observed"}]), {project_id: project, machine_id: "machine"}],
  ["decodeAgentReceived", page([{id: "receipt", project_id: project, session_id: "agent", task_id: null, message_id: "m1",
    sender: "owner", origin: "owner", kind: "note", created_at: "2026-12-01T00:00:00Z", text_preview: "Hello", truncated: false,
    delivery_state: "queued", acknowledged_at: null}], {parent_id: "agent"}), {project_id: project, parent_id: "agent"}],
  ["decodeWorkspaceActivity", {schema_version: 1, workspace_version: 1, surface: "activity", project_id: null,
    rows: [{id: "evt", project_id: project, kind: "ticket_updated", created_at: "2026-12-01T00:00:00Z", data: {reason: "Ready"}, task_id: "ticket"}],
    total: "1", has_more: false, next_cursor: null, previous_cursor: null}, {allowed_projects: [project]}],
  ["decodeWorkspaceOverview", {schema_version: 1, workspace_version: 1, surface: "overview", groups: {
    project_counts: {rows: [{id: project, project_id: project, ticket_count: "2"}], total: "1", has_more: false, next_cursor: null, previous_cursor: null}}},
    {allowed_projects: [project]}],
  ["decodeWorkspaceOverviewGroup", {schema_version: 1, workspace_version: 1, surface: "recent_reviews",
    rows: [{project_id: project, id: "rev", task_id: "ticket", key: "CL-1", title: "Review", verdict: "pass", created_at: "2026-12-01T00:00:00Z"}],
    total: "1", has_more: false, next_cursor: null, previous_cursor: null}, {allowed_projects: [project], surface: "recent_reviews"}],
  ["decodeWorkspaceSummary", {schema_version: 1, tickets_page: {tickets_available: false, requests_available: true, matched_count: "0", tasks: [],
    overview_request_count: "1", overview_requests: [{project_id: project, id: "ask", kind: "request", title: "Question", state: "open",
      project_name: "Project", task_key: "CL-1"}], previous_cursor: null, next_cursor: null, has_more: false}}, {allowed_projects: [project]}],
];

function inject(value) {
  if (Array.isArray(value)) return value.map(inject);
  if (!value || typeof value !== "object") return value;
  return Object.fromEntries([...Object.entries(value).map(([key, item]) => [key, inject(item)]), ["private_hold", "PRIVATE_MARKER"]]);
}

test("every Milestone 2 WebAssembly decoder accepts its scoped projection and drops injected fields", {skip}, () => {
  for (const [name, data, scope] of cases) {
    const decoded = core[name](wrap(inject(data)), JSON.stringify(scope));
    assert.ok(!decoded.includes("PRIVATE_MARKER"), name);
    assert.ok(JSON.parse(decoded), name);
  }
  const exported = Object.keys(core).filter(name => name.startsWith("decode"));
  const covered = new Set([...cases.map(([name]) => name), "decodeChange", "decodeBootstrap", "decodeProjects", "decodeTickets",
    "decodeCommandReceipt",
    // media-decoders.test.js covers these with the replies of the test server.
    ...["Types", "Rounds", "Round", "Counts", "Items", "Item", "Examples"].map(name => `decodeMedia${name}`),
    // ticket-server.test.js covers these with the replies of TicketTestServer.
    "decodeTriageStays", "decodeTriageBatches", "decodeBatchDetail", "decodeTicketRequests",
    "decodeTicketHealth", "decodeEarlierFiles", "decodeTicketSources", "decodeSubmissions",
    "decodeSubmissionDetail", "decodeNoteDetail", "decodeNoteDeliveries"]);
  assert.deepEqual(exported.filter(name => !covered.has(name)), []);
});

test("decoders refuse another project's scope, wrong ancestry and duplicate keys", {skip}, () => {
  const foreign = {project_id: "foreign"};
  for (const [name, data, scope] of cases) {
    const outside = scope.allowed_projects ? {allowed_projects: ["foreign"]} : {...scope, ...foreign};
    assert.throws(() => core[name](wrap(data), JSON.stringify(outside)), undefined, name);
  }
  const body = wrap(cases[1][1]).replace('"schema_version":1', '"schema_version":1,"schema_version":1');
  assert.throws(() => core.decodeRichTickets(body, JSON.stringify(local)));
  assert.throws(() => core.decodeTicketDetail(wrap(cases[8][1]), JSON.stringify({project_id: project, parent_id: "other"})));
});

test("exact revisions stay decimal strings and ticket text stays plain text", {skip}, () => {
  const decoded = JSON.parse(core.decodeRichTickets(wrap(tickets(project)), JSON.stringify(local)));
  const first = decoded.tickets_page.units[1].ticket;
  assert.equal(first.revision, "9007199254740993");
  assert.equal(first.title, "<b>Title</b>");
});

test("arranges decoded units into top-level Triages with per-status members and ordinary status sections", {skip}, () => {
  const mixed = {...ticket, id: "t2", key: "CL-3", status_category: "active", status_name: "Active"};
  const pageData = tickets(project);
  pageData.tickets_page.units.splice(2, 0, {kind: "ticket", ticket: mixed});
  const decoded = JSON.parse(core.decodeRichTickets(wrap(pageData), JSON.stringify(local)));
  const {triages, sections} = arrange(decoded.tickets_page, "status");
  assert.equal(triages.length, 1, "mixed-status Triage appears once at top");
  assert.equal(triages[0].triage.orchestrator.label, "Codex");
  assert.deepEqual(triages[0].statusGroups.map(g => [g.category, g.tickets.map(t => t.id)]), [
    ["active", ["t2"]],
    ["queued", ["ticket"]],
  ]);
  assert.deepEqual(sections.map(section => section.key), ["active"]);
  assert.deepEqual(sections[0].entries.map(item => item.id), ["loose"]);
  const occurrences = [
    ...triages.flatMap(entry => entry.members),
    ...sections.flatMap(section => section.entries),
  ];
  assert.equal(new Set(occurrences.map(item => item.id)).size, occurrences.length, "each ticket appears once");
});

test("decodeChange frames coalesce multi-projection invalidations for visible surfaces", {skip}, () => {
  const frontier = new LiveFrontier();
  frontier.reset("c0");
  const scope = JSON.stringify({allowed_projects: [project]});
  const decode = text => JSON.parse(core.decodeChange(text, scope));
  frontier.receive({type: "change", cursor: "c1"}, '{"project_id":"project","projection":"needs_you","projections":["needs_you","received"]}', decode);
  frontier.receive({type: "change", cursor: "c2"}, '{"project_id":"project","projection":"tickets"}', decode);
  const batch = frontier.take();
  assert.deepEqual([...batch.changes.get(projectSelector(project))].sort(),
    ["epics", "needs_you", "received", "tickets", "triages"]);
  assert.equal(batch.all, false);
  assert.equal(affects(batch, describe(paths.received(project, "agent", null))), true);
  assert.equal(affects(batch, describe(paths.inbox({}, null))), true);
  assert.equal(affects(batch, describe(paths.policy(project))), false);
  frontier.receive({type: "change", cursor: "c3"}, '{"project_id":"outside","projection":"tickets"}', decode);
  assert.equal(frontier.take().all, true, "an out-of-scope change forces a full visible refresh");
});

test("History-only and combined History changes decode and reach the visible History read", {skip}, () => {
  const scope = JSON.stringify({allowed_projects: [project]});
  const frontier = new LiveFrontier();
  frontier.reset("c0");
  const decode = text => JSON.parse(core.decodeChange(text, scope));
  frontier.receive({type: "change", cursor: "c1"}, '{"project_id":"project","projection":"history"}', decode);
  const only = frontier.take();
  assert.equal(only.all, false);
  assert.equal(affects(only, describe(paths.history(project, "ticket", null))), true);
  assert.equal(affects(only, describe(paths.ticket(project, "ticket"))), false);
  assert.equal(affects(only, describe(paths.tickets(project, {}, null))), false);
  frontier.receive({type: "change", cursor: "c2"}, '{"project_id":"project","projection":"tickets","projections":["tickets","history"]}', decode);
  const both = frontier.take();
  assert.equal(both.all, false);
  assert.ok(["history", "tickets"].every(name => both.changes.get(projectSelector(project)).has(name)));
});

const reviewScope = JSON.stringify(ticketScope);
const reviewPage = rows => wrap(page(rows, {parent_id: "ticket"}));

test("review continuation findings keep parent_gate through WebAssembly and render under their gate", {skip}, () => {
  const first = JSON.parse(core.decodeTicketReview(reviewPage([gate, finding]), reviewScope)).rows;
  const later = {...finding, id: "later", revision: "9223372036854775807", text: "Continued"};
  const second = JSON.parse(core.decodeTicketReview(reviewPage([later]), reviewScope)).rows;
  assert.deepEqual(second[0].parent_gate, parentGate);
  const items = reviewRows([...first, ...second]);
  assert.equal(items.length, 1, "the continuation finding joins the gate from page one");
  assert.match(items[0].textContent, /^Gate review · closed.*Fix it.*Continued/);
  const alone = reviewRows(second);
  assert.match(alone[0].textContent, /^Gate review.*Gate details not loaded.*manifest.*Continued/);
});

test("WebAssembly refuses review findings without a matching parent_gate or with oversized versions", {skip}, () => {
  const invalid = [
    {...finding, parent_gate: undefined},
    {...finding, parent_gate: {...parentGate, id: "other"}},
    {...finding, parent_gate: {...parentGate, project_id: "foreign"}},
    {...finding, parent_gate: {...parentGate, sha256: "b".repeat(64)}},
    {...finding, revision: "9223372036854775808"},
    {...finding, revision: "0"},
    {...gate, revision: "9223372036854775808"},
  ];
  for (const row of invalid) assert.throws(() => core.decodeTicketReview(reviewPage([row]), reviewScope), undefined, JSON.stringify(row));
});

function twoProjects() {
  const facets = {statuses: [], tags: [], epics: [], triages: []};
  const units = [];
  for (const id of [project, "second"]) {
    const lead = {...triage.orchestrator, label: `Lead ${id}`};
    units.push({kind: "triage", triage: {...triage, project_id: id, name: `Pass ${id}`, orchestrator: lead}},
      {kind: "ticket", ticket: {...ticket, project_id: id}});
    facets.statuses.push({...taxon, id: "status", project_id: id, name: `Status ${id}`});
    facets.tags.push({...taxon, id: "tag", project_id: id, name: `Tag ${id}`, category: null});
    facets.epics.push({id: "epic", project_id: id, name: `Epic ${id}`});
    facets.triages.push({id: "triage", project_id: id, name: `Pass ${id}`});
  }
  const counts = {scoped: "2", matched: "2", categories: [{category: "queued", count: "2"}]};
  const body = {schema_version: 1, tickets_page: {project_id: null, has_more: false, next_cursor: null, facets, units, counts}};
  return JSON.parse(core.decodeAllTickets(wrap(body), JSON.stringify({allowed_projects: [project, "second"]})));
}

function listContext(expanded, group = "status") {
  return {selected: null, expanded, sessions: new Map(), group, showProject: true, projectName: id => `Name ${id}`,
    onSelect() {}, onToggle() {}, onTriage() {}};
}

test("All Tickets keeps equal Triage, Epic and ticket IDs from two projects apart", {skip}, () => {
  const decoded = twoProjects();
  const arranged = arrange(decoded.tickets_page, "status");
  assert.equal(arranged.triages.length, 2, "one Triage header per project");
  const [one, two] = arranged.triages;
  assert.deepEqual([one.triage.project_id, two.triage.project_id], [project, "second"]);
  const toggles = ticketSections(decoded, listContext(new Set()))
    .flatMap(node => node.querySelectorAll("button"))
    .filter(node => node.dataset.key?.startsWith("triage:"));
  const keys = toggles.map(node => node.dataset.key);
  assert.equal(new Set(keys).size, 2);
  const expanded = new Set([keys[1]]);
  const nodes = ticketSections(decoded, listContext(expanded));
  const blocks = nodes.flatMap(node => node.querySelectorAll("LI")).filter(node => node.classes.has("triage"));
  assert.deepEqual(blocks.map(node => node.querySelector("button").getAttribute("aria-expanded")), ["false", "true"]);
  assert.match(blocks[0].textContent, /Pass project · Name project.*Lead project/);
  assert.match(blocks[1].textContent, /Pass second · Name second.*Lead second.*CL-1.*Epic: Epic second/);
  assert.doesNotMatch(blocks[1].textContent, /Epic project|Lead project/);
  const rows = blocks[1].querySelectorAll("button").filter(node => node.dataset.key?.startsWith("ticket:"));
  assert.deepEqual(rows.map(node => node.dataset.key), ['ticket:["second","ticket"]']);
  const withLoose = {
    ...decoded.tickets_page,
    units: [
      ...decoded.tickets_page.units,
      {kind: "ticket", ticket: {...loose, project_id: project, epic_id: "epic"}},
      {kind: "ticket", ticket: {...loose, project_id: "second", epic_id: "epic"}},
    ],
  };
  const epics = arrange(withLoose, "epic").sections;
  assert.deepEqual(epics.map(section => section.label), ["Epic project", "Epic second"]);
  const toolbar = ticketToolbar({}, decoded.tickets_page.facets, () => {}, id => `Name ${id}`);
  const options = name => toolbar.querySelectorAll("SELECT").find(node => node.getAttribute("name") === name)
    .querySelectorAll("OPTION").map(option => [option.getAttribute("value"), option.textContent]);
  assert.deepEqual(options("status").slice(-2), [
    [scopedKey(project, "status"), "Status project · Name project"],
    [scopedKey("second", "status"), "Status second · Name second"],
  ]);
  assert.deepEqual(options("tag").slice(1), [
    [scopedKey(project, "tag"), "Tag project · Name project"],
    [scopedKey("second", "tag"), "Tag second · Name second"],
  ]);
  const app = new App(core, () => {});
  app.state.projects = [project, "second"].map(id => ({id, selector: projectSelector(id), name: `Name ${id}`, tickets_readable: true}));
  app.main.load = async () => true;
  app.filter({status: scopedKey("second", "status")});
  assert.deepEqual([app.state.surface, app.state.project], ["project", "second"]);
  app.state.surface = "all";
  app.state.project = null;
  app.filter({tag: scopedKey("second", "tag")});
  assert.deepEqual([app.state.surface, app.state.project], ["project", "second"]);
});

test("a refused ticket section still refreshes remaining open sections and keeps the frontier behind", {skip}, async t => {
  const app = new App(core, () => {});
  app.state.projects = [{id: project, selector: projectSelector(project), name: "Project", tickets_readable: true}];
  app.detail.view = {kind: "ticket", project, id: "ticket", title: "CL-1"};
  app.detail.open = new Set(["review", "history"]);
  const historyBody = wrap(page([{id: "h1", project_id: project, task_id: "ticket", kind: "message", event: "message_saved",
    actor: "owner", origin: "owner", occurred_at: "2026-12-11T00:00:00Z", text_preview: "Updated history", truncated: false,
    delivery_state: "queued"}], {parent_id: "ticket"}));
  const detailBody = wrap({schema_version: 1, item: {summary: ticket, brief: "", acceptance: [], evidence: null}});
  const seen = [];
  t.mock.method(globalThis, "fetch", async path => {
    seen.push(path);
    if (path.includes("/review")) return new Response('{"error":{"code":"RESULT_TOO_LARGE"}}', {status: 413, headers: {"Content-Type": "application/json"}});
    if (path.includes("/history")) return new Response(historyBody, {status: 200, headers: {"Content-Type": "application/json"}});
    return new Response(detailBody, {status: 200, headers: {"Content-Type": "application/json"}});
  });
  await assert.rejects(app.detail.load("passive"), error => error.status === 413 && error.code === "RESULT_TOO_LARGE");
  assert.equal(seen.some(path => path.includes("/history")), true, "history still refreshes after review 413");
  assert.equal(app.detail.sections.get("review").status, "error");
  assert.equal(app.detail.sections.get("history").rows[0].text_preview, "Updated history");
  t.mock.method(globalThis, "fetch", async () =>
    new Response('{"error":{"code":"RESULT_TOO_LARGE"}}', {status: 413, headers: {"Content-Type": "application/json"}}));
  const initialError = await app.main.load("initial");
  assert.equal(initialError instanceof ReadRefused, true);
  assert.deepEqual([initialError.status, initialError.code], [413, "RESULT_TOO_LARGE"]);
  assert.match(failureText(initialError), /RESULT_TOO_LARGE/);
});

test("a bare 403 wipes protected DOM, media and page memory at once; a scoped 403 keeps them", {skip}, async t => {
  let workspace;
  const app = new App(core, () => workspace.revoke("Checklist access is required."));
  workspace = new Workspace(app);
  app.state.projects = [{id: project, selector: projectSelector(project), name: "Project"}];
  app.paintRail();
  ui.mainHeading.textContent = "Project · Tickets";
  ui.list.replaceChildren(...ticketSections(twoProjects(), app.listContext()));
  const slot = app.shelf.image("thumb", "/v1/web/projects/x/icon/o?object_version=1", {className: "media-thumb", alt: ""}, () => null);
  ui.detailBody.replaceChildren(slot);
  await new Promise(resolve => setImmediate(resolve));
  app.cache.put(paths.epics(project, null), '"e"', "{}", 2);
  const generation = app.cache.sessionGeneration;
  const read = path => app.run(new Lane(), signal => app.reader.json(path, "decodePolicy", local, signal));
  const forbidden = '{"error":{"code":"CAPABILITY_FORBIDDEN"}}';
  const fetch = t.mock.method(globalThis, "fetch", async () => new Response(forbidden, {status: 403, headers: {"Content-Type": "application/json"}}));
  await assert.rejects(read(paths.policy(project)), error => error.capability === "projects_read");
  assert.deepEqual([ui.list.childNodes.length > 0, app.cache.size, ui.projects.childNodes.length], [true, 1, 1]);
  fetch.mock.mockImplementation(async () => new Response(null, {status: 403}));
  await assert.rejects(read(paths.epics(project, null)), AccessRequired);
  assert.deepEqual([ui.list.childNodes.length, ui.projects.childNodes.length, ui.mainHeading.textContent], [0, 0, "Checklist"]);
  assert.doesNotMatch(ui.detailBody.textContent + ui.detailHeading.textContent, /CL-1|Title|Project/);
  assert.deepEqual([app.cache.size, app.cache.sessionGeneration, app.shelf.size], [0, generation + 1, 0]);
  const image = slot.querySelector("img");
  assert.deepEqual([image.getAttribute("src"), image.dataset.released], [null, "true"], "media is blanked");
  assert.equal(app.state.projects.length, 0);
});

const rowNode = (nodes, id) => nodes.flatMap(node => node.querySelectorAll("button"))
  .find(node => node.dataset.key === `ticket:${scopedKey(project, id)}`);
const waitBadges = row => row.querySelectorAll("SPAN").filter(node => node.dataset.tone === "waiting").map(node => node.textContent);
const progressOf = row => row.querySelectorAll("SPAN").find(node => node.classes.has("progress")) ?? null;

/** A Triage member and an ordinary row held by active attempts, plus an idle queued row. */
function activePage(looseActive = {}) {
  const member = {...ticket, status_category: "active", status_name: "Active", waiting_for_resource: "capture window",
    active_progress: "é".repeat(200), active_progress_truncated: true};
  const active = {...loose, waiting_for_resource: "build window", active_progress: "Building the warm tree",
    active_progress_truncated: false, ...looseActive};
  const idle = {...loose, id: "idle", key: "CL-9", status_category: "queued", status_name: "Queued"};
  const data = tickets(project);
  data.tickets_page.units = [{kind: "triage", triage}, ...[member, active, idle].map(row => ({kind: "ticket", ticket: row}))];
  return JSON.parse(core.decodeRichTickets(wrap(data), JSON.stringify(local)));
}

test("ordinary and Triage member rows show the active attempt's wait and progress; idle rows show neither", {skip}, () => {
  const nodes = ticketSections(activePage(), listContext(new Set([triageDisclosureKey(triage)])));
  const [member, active, idle] = ["ticket", "loose", "idle"].map(id => rowNode(nodes, id));
  assert.deepEqual(waitBadges(active), ["Waiting: build window"]);
  assert.equal(progressOf(active).textContent, "Progress: Building the warm tree");
  assert.equal(progressOf(active).getAttribute("title"), "Building the warm tree");
  assert.deepEqual(waitBadges(member), ["Waiting: capture window"]);
  assert.equal(progressOf(member).getAttribute("title"), `${"é".repeat(200)}…`, "a truncated preview says so");
  assert.deepEqual([waitBadges(idle), progressOf(idle)], [[], null]);
  assert.match(active.textContent, /CL-2.*Active.*Waiting: build window.*Progress: Building the warm tree/);
});

test("a row delta updates the progress and clears the wait, then clears both when the attempt ends", {skip}, () => {
  const filters = {group: "status", order: "manual", archived: false};
  const deltaFor = page => ({...page, tickets_page: {...page.tickets_page,
    units: page.tickets_page.units.filter(unit => unit.kind === "ticket" && unit.ticket.id === "loose")}});
  const resumed = activePage({waiting_for_resource: null, active_progress: "Captured; running checks"});
  const first = applyTicketDeltas(activePage(), deltaFor(resumed), [scopedKey(project, "loose")], filters);
  assert.equal(first.applied, true);
  const updated = rowNode(ticketSections(first.data, listContext(new Set())), "loose");
  assert.deepEqual(waitBadges(updated), []);
  assert.equal(progressOf(updated).textContent, "Progress: Captured; running checks");
  const ended = activePage({waiting_for_resource: null, active_progress: null, active_progress_truncated: null});
  const second = applyTicketDeltas(first.data, deltaFor(ended), [scopedKey(project, "loose")], filters);
  const cleared = rowNode(ticketSections(second.data, listContext(new Set())), "loose");
  assert.deepEqual([second.applied, waitBadges(cleared), progressOf(cleared)], [true, [], null]);
});

test("blank or missing active attempt text renders nothing", () => {
  assert.deepEqual(activeAttempt({}), {wait: "", progress: ""});
  assert.deepEqual(activeAttempt({waiting_for_resource: "  ", active_progress: " ", active_progress_truncated: true}),
    {wait: "", progress: ""});
  assert.deepEqual(activeAttempt({waiting_for_resource: " capture window ", active_progress: "Half", active_progress_truncated: false}),
    {wait: "capture window", progress: "Half"});
});
