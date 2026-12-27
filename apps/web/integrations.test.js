import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";

installDom();

const {App} = await import("./app.js");
const {ProjectionCache, affects, resolveDeltaUpdates} = await import("./cache.js");
const {replace} = await import("./dom.js");
const {changeClasses} = await import("./events.js");
const {
  batchHasIntegration, formatActiveRun, formatCountSummary, formatInterval,
  integrationsPath, isIntegrationEvent, normalizeIntegrationsPayload, reasonCopy,
} = await import("./integrations-model.js");
const {integrationsView} = await import("./integrations-view.js");
const {renderRail, ui} = await import("./layout.js");
const {refreshIntegrationsFlag} = await import("./live.js");
const {applyTicketDeltas} = await import("./loader.js");
const {MainPane} = await import("./main-pane.js");
const {applySavedNav, defaultFilters, extractNav, initialState, navToHash, parseNavHash} = await import("./navigation.js");
const {AccessRequired, BrowserSession} = await import("./read.js");
const {cacheable, describe, paths, projectSelector} = await import("./routes.js");

const jsonHeaders = {"Content-Type": "application/json"};
const projectA = "proj-sudoku";
const projectB = "proj-secret";
const projectNames = {[projectA]: "Sudoku Haven", [projectB]: "Hidden Project"};

const fourProviders = [
  {
    id: "github", display_name: "GitHub", category: "code_host",
    item_noun: {singular: "issue", plural: "issues"}, scope_noun: {singular: "repository", plural: "repositories"},
    host_allowlist_templates: ["api.github.com", "github.com"],
  },
  {
    id: "sentry", display_name: "Sentry", category: "error_monitor",
    item_noun: {singular: "error", plural: "errors"}, scope_noun: {singular: "project", plural: "projects"},
    host_allowlist_templates: ["sentry.io", "*.sentry.io"],
  },
  {
    id: "gitea", display_name: "Gitea", category: "code_host",
    item_noun: {singular: "issue", plural: "issues"}, scope_noun: {singular: "repository", plural: "repositories"},
    host_allowlist_templates: ["{host}"],
  },
  {
    id: "example_tracker", display_name: "Example Tracker", category: "issue_tracker",
    item_noun: {singular: "case", plural: "cases"}, scope_noun: {singular: "board", plural: "boards"},
    host_allowlist_templates: ["tracker.example.test"],
  },
];

function sampleAccounts() {
  return [
    {
      id: "conn-gh", provider_id: "github", host: "api.github.com", account_display: "acme-checklist",
      state: "active", revision: 3, last_checked_at: "2026-12-26T16:10:00Z",
    },
    {
      id: "conn-sentry", provider_id: "sentry", host: "sentry.io", account_display: "acme-sentry",
      state: "needs_attention", revision: 2, reason_code: "vault_unavailable",
      status_message: "The saved secret could not be read.", last_checked_at: "2026-12-26T16:10:00Z",
    },
    {
      id: "conn-gitea", provider_id: "gitea", host: "git.nalgrove.home.arpa:3000", account_display: "checklist-bot",
      state: "active", revision: 1, last_checked_at: "2026-12-26T16:10:00Z",
    },
    {id: "conn-ex", provider_id: "example_tracker", host: "tracker.example.test", account_display: "tracker-bot", state: "revoked", revision: 4},
    {id: "conn-hidden", provider_id: "github", host: "api.github.com", account_display: "secret-org-bot", state: "active", revision: 1},
    {id: "conn-unlinked", provider_id: "github", host: "api.github.com", account_display: "orphan-bot", state: "active", revision: 1},
  ];
}

function sampleLinks() {
  return [
    {
      id: "link-gh", connection_id: "conn-gh", provider_id: "github", host: "api.github.com",
      external_scope: "acme/sudoku", scope_display: "acme/sudoku",
      scope_url: "https://github.com/acme/sudoku", visibility: "public", project_id: projectA,
      epic_mode: "existing", epic_id: "ep-1", epic_name: "Player reports", start_mode: "all_open",
      activity_notes_enabled: true, per_run_cap: 25, state: "active", health_state: "healthy",
      last_run_summary: {new: 2, skipped: 31, carried_over: 14, failed: 0}, revision: 2, updated_at: "2026-12-26T16:10:00Z",
    },
    {
      id: "link-sentry", connection_id: "conn-sentry", provider_id: "sentry", host: "sentry.io",
      external_scope: "acme/sudoku-ios", scope_display: "acme/sudoku-ios",
      scope_url: "https://us.sentry.io/organizations/acme/projects/sudoku-ios/", visibility: "private", project_id: projectA,
      epic_mode: "create_on_first_item", start_mode: "only_new", activity_notes_enabled: false, per_run_cap: 25,
      state: "active", health_state: "healthy", last_run_summary: null, revision: 1, updated_at: "2026-12-26T16:10:00Z",
    },
    {
      id: "link-gitea", connection_id: "conn-gitea", provider_id: "gitea", host: "git.nalgrove.home.arpa:3000",
      external_scope: "fleet/sudoku", scope_display: "fleet/sudoku",
      scope_url: "https://git.nalgrove.home.arpa:3000/fleet/sudoku", visibility: "private", project_id: projectA,
      epic_mode: "existing", epic_id: "ep-2", epic_name: "Internal", start_mode: "all_open",
      activity_notes_enabled: true, per_run_cap: 25, state: "active", health_state: "needs_attention",
      last_error_code: "scope_not_found", last_run_summary: {new: 0, skipped: 0, carried_over: 0, failed: 1},
      revision: 1, updated_at: "2026-12-26T16:10:00Z",
    },
    {
      id: "link-ex", connection_id: "conn-ex", provider_id: "example_tracker", host: "tracker.example.test",
      external_scope: "team/board-1", scope_display: "team/board-1",
      scope_url: "https://tracker.example.test/team/board-1", visibility: "private", project_id: projectA,
      epic_mode: "create_on_first_item", start_mode: "all_open", activity_notes_enabled: true, per_run_cap: 25,
      state: "no_account", health_state: "healthy", last_run_summary: null, revision: 1, updated_at: "2026-12-26T16:10:00Z",
    },
    {
      id: "link-hidden", connection_id: "conn-hidden", provider_id: "github", host: "api.github.com",
      external_scope: "secret/repo", scope_display: "secret/repo",
      scope_url: "https://github.com/secret/repo", visibility: "private", project_id: projectB,
      epic_mode: "create_on_first_item", start_mode: "all_open", activity_notes_enabled: true, per_run_cap: 25,
      state: "active", health_state: "healthy", last_run_summary: {new: 9, skipped: 0, carried_over: 0, failed: 0},
      revision: 1, updated_at: "2026-12-26T16:10:00Z",
    },
  ];
}

function samplePayload(overrides = {}) {
  return {
    schema_version: 1, providers: fourProviders, interval_hours: 48,
    next_run_at: "2026-12-28T16:10:00Z", active_run: null, paused_restore_count: 0,
    last_run: {
      id: "run-1", scope_kind: "global", trigger: "schedule", state: "succeeded",
      links_total: 4, links_done: 4, counts: {new: 3, skipped: 12, carried_over: 0, failed: 1},
      per_link_results: [], finished_at: "2026-12-26T16:10:00Z", created_at: "2026-12-26T16:08:00Z",
    },
    accounts: sampleAccounts(), links: sampleLinks(), has_more: false, next_cursor: null,
    ...overrides,
  };
}

function assertStrictlyReadOnly(nodes) {
  const all = nodes.flatMap(node => [node, ...node.querySelectorAll("*")]);
  const bad = all.filter(node => new Set(["FORM", "INPUT", "SELECT", "TEXTAREA", "BUTTON"]).has(node.tagName));
  assert.deepEqual(bad.map(n => n.tagName), [], "Integrations status view must render ZERO form controls or buttons");
  const fullText = nodes.map(n => n.textContent).join("\n");
  for (const banned of ["Add account", "Check now", "Check all projects", "Resume all", "Replace token", "Disconnect…", "Remove link", "SHOULD_NEVER_RENDER_SECRET", "SENTRY_TOKEN_PRIVATE", "github_app_installation"]) {
    assert.equal(fullText.includes(banned), false, `Forbidden text rendered: ${banned}`);
  }
  assert.doesNotMatch(fullText, /\bDisconnect\b/);
}

test("renders GitHub, Sentry, Gitea and synthetic 4th provider purely from registry with quiet healthy accounts and focusable link keys", () => {
  const model = normalizeIntegrationsPayload(samplePayload(), [projectA]);
  assert.deepEqual(model.accounts.map(c => c.id), ["conn-gh", "conn-sentry", "conn-gitea", "conn-ex"]);
  const nodes = integrationsView(model, {projectName: id => projectNames[id]});
  assertStrictlyReadOnly(nodes);

  const text = nodes.map(n => n.textContent).join("\n");
  assert.match(text, /Connected as acme-checklist/);
  assert.match(text, /Needs attention · The saved secret could not be read\./);
  assert.match(text, /git\.nalgrove\.home\.arpa:3000/);
  assert.match(text, /Example Tracker/);
  assert.match(text, /2 new tickets · 14 left for the next check/);
  assert.match(text, /No activity notes/);
  assert.match(text, /Waiting for the account/);
  assert.match(text, /This repository was moved, deleted or hidden from the account\./);
  assert.doesNotMatch(text, /secret-org-bot|orphan-bot|Hidden Project|secret\/repo|vault_unavailable|scope_not_found/);

  const links = nodes.flatMap(n => n.querySelectorAll("A"));
  assert.deepEqual(links.map(a => a.dataset.key), ["link-open:link-gh", "link-open:link-sentry", "link-open:link-gitea", "link-open:link-ex"]);
  assert.equal(nodes.flatMap(n => n.querySelectorAll("LI")).some(li => Boolean(li.dataset.key)), false, "data-key sits on focusable <a>, not <li>");
  replace(ui.list, nodes, {passive: false});
  links[0].focus();
  replace(ui.list, integrationsView(model, {projectName: id => projectNames[id]}), {passive: true});
  assert.equal(document.activeElement.dataset.key, "link-open:link-gh");
});

test("paused-after-restore banner is not repeated per row, active run avoids duplicate wording, unknown account state is neutral", () => {
  const paused = normalizeIntegrationsPayload(samplePayload({
    interval_hours: null,
    active_run: {state: "running", links_done: 3, links_total: 8},
    last_run: {state: "failed", counts: {new: 0, skipped: 0, carried_over: 0, failed: 0}, finished_at: "2026-12-26T12:00:00Z"},
    accounts: [{id: "conn-gh", provider_id: "github", host: "api.github.com", account_display: "bot", state: "future_state", revision: 1}],
    links: sampleLinks().slice(0, 1).map(l => ({...l, state: "paused_restore"})),
  }), [projectA]);
  const nodes = integrationsView({...paused, truncated: true}, {projectName: id => projectNames[id]});
  assertStrictlyReadOnly(nodes);
  const text = nodes.map(n => n.textContent).join("\n");
  assert.equal(text.match(/Resume them in the Mac app/g)?.length ?? 0, 1, "restore guidance appears once in banner, not repeated per link");
  assert.match(text, /Paused/);
  assert.match(text, /3 of 8 checked/);
  assert.doesNotMatch(text, /Checking now.*Checking now/);
  assert.match(text, /Status unknown/);
  assert.doesNotMatch(text, /Connected as bot/);
  assert.match(text, /More linked projects exist than can be shown here\./);
  assert.match(text, /This check failed\. The next check tries again\./);
  assert.equal(formatInterval(168), "Every 7 days");
  assert.equal(formatActiveRun({state: "queued"}), "Check starts soon");
  assert.equal(formatActiveRun({state: "waiting", wait_reason: "backup_capture"}), "Waiting for a backup to finish");
  assert.equal(formatCountSummary({new: 0, skipped: 5, carried_over: 0, failed: 0}, false), "Nothing new");
  assert.equal(reasonCopy("unknown_future_code"), "This check failed. The next check tries again.");
});

test("entering Integrations from All Tickets preserves content on passive 503, handles 404 + rail repaint, fails closed on empty projects, and wipes on 401", async t => {
  let revoked = 0;
  const app = new App({decodeAllTickets: text => text}, () => { revoked += 1; });
  app.session = new BrowserSession(() => { revoked += 1; });
  app.adopt([{id: projectA, name: "Sudoku Haven", selector: projectSelector(projectA), tickets_readable: true}], false, true);
  assert.ok(ui.workspaceNav.querySelector('[data-key="nav:integrations"]'), "renderRail mounts Integrations after Agents when hasIntegrations is true");

  const emptyTickets = {
    schema_version: 1,
    tickets_page: {counts: {matched: "0", scoped: "0", categories: []}, has_more: false, next_cursor: null, facets: {statuses: [], tags: [], epics: [], triages: []}, units: []},
  };
  let mode = "ok";
  let pageCount = 0;
  t.mock.method(globalThis, "fetch", async path => {
    if (path.startsWith("/v1/tickets")) return new Response(JSON.stringify(emptyTickets), {status: 200, headers: jsonHeaders});
    assert.ok(path.startsWith("/v1/integrations?limit=50") || path.startsWith("/v1/integrations?limit=1"));
    if (mode === "404") return new Response('{"error":{"code":"NOT_FOUND"}}', {status: 404, headers: jsonHeaders});
    if (mode === "503") return new Response(null, {status: 503});
    if (mode === "401") return new Response(null, {status: 401});
    if (mode === "paged") {
      pageCount += 1;
      return new Response(JSON.stringify(samplePayload({has_more: true, next_cursor: `c${pageCount}`})), {status: 200, headers: jsonHeaders});
    }
    return new Response(JSON.stringify(samplePayload()), {status: 200, headers: {...jsonHeaders, ETag: '"int-1"'}});
  });

  // 1. Enter All Tickets first, then navigate to Integrations.
  assert.equal(await app.main.load("enter"), true);
  app.state.surface = "integrations";
  assert.equal(await app.main.load("enter"), true);
  assert.match(ui.list.textContent, /Sudoku Haven/);
  app.main.render("passive");
  assert.match(ui.list.textContent, /Sudoku Haven/, "views.integrations supports MainPane.render()");

  // 2. Passive 503 keeps Integrations content visible and marks Not up to date.
  mode = "503";
  await assert.rejects(app.main.load("passive"));
  assert.match(ui.list.textContent, /Sudoku Haven/);
  assert.equal(ui.status.textContent, "Not up to date");

  // 3. Truncated pagination stops after maxPages with calm notice.
  mode = "paged";
  assert.equal(await app.main.load("enter"), true);
  assert.equal(pageCount, 10);
  assert.match(ui.list.textContent, /More linked projects exist than can be shown here\./);

  // 4. Empty readable projects fails closed (shows zero links/accounts even if server returned rows).
  mode = "ok";
  app.state.projects = [];
  assert.equal(await app.main.load("enter"), true);
  assert.match(ui.list.textContent, /No integrations are linked to your projects yet\./);
  assert.doesNotMatch(ui.list.textContent, /acme-checklist|Sudoku Haven/);

  // 5. Older server 404 hides rail entry immediately.
  app.state.projects = [{id: projectA, name: "Sudoku Haven", selector: projectSelector(projectA), tickets_readable: true}];
  app.state.hasIntegrations = true;
  mode = "404";
  assert.equal(await app.main.load("enter"), true);
  assert.equal(app.state.integrationsSupported, false);
  assert.equal(ui.workspaceNav.querySelector('[data-key="nav:integrations"]'), null, "404 repaints rail without Integrations");

  // 6. 401 wipes via AccessRequired.
  mode = "401";
  await assert.rejects(app.main.load("enter"), AccessRequired);
  assert.equal(revoked, 1);
});

test("renderRail, adopt preservation, live integration events and refreshIntegrationsFlag stay in sync", async t => {
  const projects = [{id: projectA, name: "Sudoku Haven"}];
  const state = {...initialState(), projects, hasIntegrations: true, surface: "integrations"};
  renderRail(state, () => {});
  const keys = ui.workspaceNav.querySelectorAll("BUTTON").map(b => b.dataset.key);
  assert.deepEqual(keys, ["nav:overview", "nav:all", "nav:inbox", "nav:agents", "nav:activity", "nav:integrations"]);

  const hash = navToHash(extractNav(state));
  assert.equal(hash, "#surface=integrations");
  const restored = initialState();
  applySavedNav(restored, parseNavHash(hash), projects);
  assert.equal(restored.surface, "integrations");

  const app = new App({}, () => {});
  app.adopt(projects, false, true);
  assert.equal(app.state.hasIntegrations, true);
  app.adopt(projects, true, null);
  assert.equal(app.state.hasIntegrations, true, "hasIntegrations preserved across resets");

  const change = {project_id: projectA, projection: "integration"};
  assert.equal(isIntegrationEvent(change), true);
  const classes = changeClasses(change);
  const batch = {all: false, changes: new Map([[projectSelector(projectA), classes]])};
  assert.equal(batchHasIntegration(batch), true);
  assert.equal(affects(batch, describe(integrationsPath(null)), integrationsPath(null)), true);
  assert.equal(affects(batch, describe(paths.allTickets({}, null)), paths.allTickets({}, null)), true);
  assert.equal(affects(batch, describe(paths.ticket(projectA, "t-1")), paths.ticket(projectA, "t-1")), true);
  assert.equal(cacheable(integrationsPath(null)), true);

  t.mock.method(globalThis, "fetch", async () =>
    new Response(JSON.stringify(samplePayload({links: [], accounts: []})), {status: 200, headers: jsonHeaders}));
  await refreshIntegrationsFlag(app, new AbortController().signal);
  assert.equal(app.state.hasIntegrations, false);
  assert.equal(ui.workspaceNav.querySelector('[data-key="nav:integrations"]'), null);
});

test("multi-item rows under active source filter trigger full reload instead of dropping matching secondary links (CL-757 #3)", () => {
  const multiRow = {
    id: "t-multi", project_id: projectA, key: "SH-90", title: "Dual-linked ticket",
    status_id: "st-q", status_name: "Queued", status_category: "queued", readiness: "ready",
    revision: "2", actual_assignee: null, planned_assignee: null, priority: "normal", kind: "bug",
    epic_id: null, triage_id: null, archived: false, order: 1, updated_at: "2026-12-26T16:10:00Z", tags: [],
    source: {
      provider_id: "github", provider_name: "GitHub", category: "code_host", normalized_state: "open",
      short_ref: "#90", external_key: "acme/sudoku#90", state_label: "Open", more_count: 1, update_failed: false,
    },
  };
  const sentryClosed = {...defaultFilters(), source_provider: "sentry", external_state: "closed"};
  const pageData = {
    schema_version: 1,
    tickets_page: {
      project_id: projectA, has_more: false, next_cursor: null,
      counts: {matched: "1", scoped: "1", categories: [{category: "queued", count: "1"}]},
      facets: {statuses: [], tags: [], epics: [], triages: []},
      units: [{kind: "ticket", ticket: multiRow}],
    },
  };
  const selector = projectSelector(projectA);
  const deltas = new Map([[selector, new Map([["t-multi", "3"]])]]);
  const state = {projects: [{id: projectA, selector}], surface: "project", project: projectA, expanded: new Set(), filters: sentryClosed};

  assert.equal(resolveDeltaUpdates(deltas, {kind: "tickets", data: pageData}, state), null, "resolveDeltaUpdates reloads when a loaded row has more_count > 0");
  const patched = applyTicketDeltas(pageData, pageData, [`${projectA}:t-multi`], sentryClosed);
  assert.equal(patched.applied, false, "applyTicketDeltas never drops a multi-item row under an active source filter");
  assert.equal(patched.reason, "source_filter_ambiguous");

  const emptyPage = {...pageData, tickets_page: {...pageData.tickets_page, units: [], counts: {matched: "0", scoped: "0", categories: []}}};
  const entered = applyTicketDeltas(emptyPage, pageData, [`${projectA}:t-multi`], sentryClosed);
  assert.equal(entered.applied, false, "newly returned multi-item delta also reloads so secondary matches are not missed");
});
