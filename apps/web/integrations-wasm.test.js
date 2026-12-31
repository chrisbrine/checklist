import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {loadWebCore} from "./testing/web-core.js";

installDom();

const {core, skip} = await loadWebCore();
const {App} = await import("./app.js");
const {affects, cachePageFacets} = await import("./cache.js");
const {ticketDetail} = await import("./detail-view.js");
const {changeClasses} = await import("./events.js");
const {buildFilterPopover} = await import("./ticket-filter.js");
const {batchHasIntegration, isIntegrationEvent} = await import("./integrations-model.js");
const {ui} = await import("./layout.js");
const {defaultFilters} = await import("./navigation.js");
const {describe, paths, projectSelector} = await import("./routes.js");
const {ticketSections} = await import("./tickets-view.js");

const projectId = "proj-sudoku";
const selector = projectSelector(projectId);
const envelope = data => JSON.stringify({data});
const tag = (id, name) => ({id, name, color: null});

function baseTicketRow(overrides = {}) {
  return {
    id: "t-1", project_id: projectId, key: "SH-212", title: "Crash opening daily puzzle",
    status_id: "st-q", status_name: "Queued", status_category: "queued", readiness: "draft",
    kind: "bug", priority: "high", revision: "3", archived: false, order: "1",
    actual_assignee: null, planned_assignee: null, epic_id: null, triage_id: null,
    waiting_for_resource: null, active_progress: null, active_progress_truncated: null,
    updated_at: "2026-12-26T16:10:00Z",
    tags: [tag("tag-bug", "bug"), tag("tag-src", "source:gitea")],
    ...overrides,
  };
}

function detailProviders() {
  return [
    {
      id: "github", display_name: "GitHub", category: "code_host",
      item_noun: {singular: "issue", plural: "issues"}, scope_noun: {singular: "repository", plural: "repositories"},
      host: {mode: "fixed", default_host: "api.github.com"}, host_allowlist_templates: ["api.github.com", "github.com"],
    },
    {
      id: "sentry", display_name: "Sentry", category: "error_monitor",
      item_noun: {singular: "error", plural: "errors"}, scope_noun: {singular: "project", plural: "projects"},
      host: {mode: "fixed", default_host: "sentry.io"}, host_allowlist_templates: ["sentry.io", "*.sentry.io"],
    },
    {
      id: "gitea", display_name: "Gitea", category: "code_host",
      item_noun: {singular: "issue", plural: "issues"}, scope_noun: {singular: "repository", plural: "repositories"},
      host: {mode: "configurable", default_host: null}, host_allowlist_templates: ["{host}"],
    },
    {
      id: "example_tracker", display_name: "Example Tracker", category: "issue_tracker",
      item_noun: {singular: "case", plural: "cases"}, scope_noun: {singular: "board", plural: "boards"},
      host: {mode: "fixed", default_host: "tracker.example.test"}, host_allowlist_templates: ["tracker.example.test"],
    },
  ];
}

function ticketPageJson(ticket, sources = null) {
  return envelope({
    schema_version: 1,
    tickets_page: {
      project_id: projectId,
      counts: {scoped: "1", matched: "1", categories: [{category: "queued", count: "1"}]},
      has_more: false, next_cursor: null,
      facets: {statuses: [], tags: [], epics: [], triages: [], ...(sources ? {sources} : {})},
      units: [{kind: "ticket", ticket}],
    },
  });
}

test("real Wasm decoder: bootstrap.has_integrations mounts Integrations rail entry and decodes integration SSE change", {skip}, () => {
  const bootRaw = JSON.stringify({
    data: {projects: [{id: projectId, selector, name: "Sudoku Haven", tickets_readable: true}], has_more: false, next_cursor: null},
    events_covered: true, event_cursor: "cur-1", has_integrations: true,
  });
  const boot = JSON.parse(core.decodeBootstrap(bootRaw));
  assert.equal(boot.has_integrations, true);
  const app = new App(core, () => {});
  app.adopt(boot.projects, false, boot.has_integrations);
  assert.deepEqual(
    ui.workspaceNav.querySelectorAll("BUTTON").map(btn => btn.dataset.key),
    ["nav:overview", "nav:agents", "nav:inbox", "nav:activity", "nav:all", "nav:integrations"],
  );

  const decodedChange = JSON.parse(core.decodeChange(
    JSON.stringify({project_id: projectId, projection: "integration"}),
    JSON.stringify({allowed_projects: [projectId]}),
  ));
  assert.equal(isIntegrationEvent(decodedChange), true);
  const batch = {all: false, changes: new Map([[selector, changeClasses(decodedChange)]])};
  assert.equal(batchHasIntegration(batch), true);
  assert.equal(affects(batch, describe(paths.integrations(null)), paths.integrations(null)), true);
  assert.equal(affects(batch, describe(paths.tickets(projectId, {}, null)), paths.tickets(projectId, {}, null)), true);
  assert.equal(affects(batch, describe(paths.ticket(projectId, "t-1")), paths.ticket(projectId, "t-1")), true);
  assert.equal(affects(batch, describe(paths.policy(projectId)), paths.policy(projectId)), false);
});

test("real Wasm decoder: ticket list preserves source badge and facets.sources across facet cache and renders toolbar/row", {skip}, () => {
  const ticket = baseTicketRow({
    source: {
      provider_id: "gitea", provider_name: "Gitea", category: "code_host",
      short_ref: "#77", external_key: "fleet/sudoku#77", normalized_state: "open",
      state_label: "Open", observed_at: "2026-12-26T16:10:00Z", more_count: 1, update_failed: false,
    },
  });
  const sources = [
    {id: "github", name: "GitHub", count: 3}, {id: "sentry", name: "Sentry", count: 2},
    {id: "gitea", name: "Gitea", count: 1}, {id: "example_tracker", name: "Example Tracker", count: 1},
  ];
  const scope = JSON.stringify({project_id: projectId});
  const first = JSON.parse(core.decodeRichTickets(ticketPageJson(ticket, sources), scope));
  assert.deepEqual(first.tickets_page.facets.sources, sources);
  assert.equal(first.tickets_page.units[0].ticket.source.provider_id, "gitea");

  const facetCache = new Map();
  cachePageFacets(facetCache, projectId, {kind: "tickets", data: first});
  const second = JSON.parse(core.decodeRichTickets(ticketPageJson(ticket), scope));
  const cached = cachePageFacets(facetCache, projectId, {kind: "tickets", data: second});
  assert.deepEqual(cached.data.tickets_page.facets.sources, sources);

  const popNodes = buildFilterPopover({
    filters: defaultFilters(), facets: cached.data.tickets_page.facets, projectName: null,
    workers: null, searchMap: new Map(), onFilter() {}, onRefresh() {},
  });
  const sourceSelect = popNodes.flatMap(n => n.querySelectorAll("SELECT")).find(s => s.getAttribute("name") === "source_provider");
  assert.ok(sourceSelect);
  assert.match(sourceSelect.textContent, /Example Tracker/);

  const rows = ticketSections(cached.data, {
    selected: null, expanded: new Set(), group: "status", statusFilter: "all",
    showProject: false, projectName: () => "Sudoku Haven", onSelect() {}, onToggle() {},
  });
  const rowText = rows.map(n => n.textContent).join("\n");
  assert.match(rowText, /Gitea #77 \+1/);
  assert.doesNotMatch(rowText, /source:gitea/);
});

test("real Wasm decoder: ticket detail preserves external_refs with host + providers and renders allowlisted links, counts and failed copy", {skip}, () => {
  const detailRaw = envelope({
    schema_version: 1,
    item: {
      summary: baseTicketRow(), brief: "Repro steps", acceptance: [], evidence: null,
      providers: detailProviders(),
      external_refs: [
        {
          provider_id: "gitea", provider_name: "Gitea", category: "code_host",
          host: "git.nalgrove.home.arpa:3000", external_key: "fleet/sudoku#77", short_ref: "#77",
          url: "https://git.nalgrove.home.arpa:3000/fleet/sudoku/issues/77", relation: "imported",
          normalized_state: "open", state_label: "Open", observed_at: "2026-12-26T16:10:00Z", visibility: "private",
          planned: {on_done_text: "Closes the issue with a comment.", on_cancel_text: "Comments only."},
        },
        {
          provider_id: "sentry", provider_name: "Sentry", category: "error_monitor",
          external_key: "SUDOKU-9C", short_ref: "SUDOKU-9C",
          url: "https://us.sentry.io/organizations/acme/issues/99/", relation: "linked",
          normalized_state: "open", state_label: "Unresolved", observed_at: "2026-12-26T16:10:00Z", visibility: "private",
          counts: {events: 420, users: 19, last_seen_at: "2026-12-26T15:00:00Z"},
        },
        {
          provider_id: "example_tracker", provider_name: "Example Tracker", category: "issue_tracker",
          external_key: "EX-12", short_ref: "EX-12",
          url: "https://tracker.example.test/cases/12", relation: "linked",
          normalized_state: "open", state_label: "Open", observed_at: "2026-12-26T16:10:00Z", visibility: "public",
          last_receipt: {state: "failed", text: "raw", at: "2026-12-26T16:11:00Z", reason_code: "credential_rejected"},
        },
      ],
    },
  });
  const decoded = JSON.parse(core.decodeTicketDetail(detailRaw, JSON.stringify({project_id: projectId, parent_id: "t-1"})));
  const nodes = ticketDetail(decoded.item, {
    open: new Set(), state: new Map(), facetName: () => "", onSection() {}, onMore() {},
  });
  const card = nodes.find(n => n?.classes?.has("ext-card"));
  assert.ok(card);
  assert.deepEqual(card.querySelectorAll("A").map(a => a.getAttribute("href")), [
    "https://git.nalgrove.home.arpa:3000/fleet/sudoku/issues/77",
    "https://us.sentry.io/organizations/acme/issues/99/",
    "https://tracker.example.test/cases/12",
  ]);
  assert.match(card.textContent, /420 events · 19 users/);
  assert.match(card.textContent, /Could not update the case\. Example Tracker refused the token\./);
  assert.doesNotMatch(nodes.map(n => n?.textContent ?? "").join("\n"), /source:gitea/);
});
