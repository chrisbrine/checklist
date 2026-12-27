import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";

installDom();

const {cachePageFacets, fetchProjectFacets, mergeFacets, resolveDeltaUpdates} = await import("./cache.js");
const {ticketDetail} = await import("./detail-view.js");
const {replace} = await import("./dom.js");
const {ticketMatchesFilters, ticketToolbar} = await import("./filters-view.js");
const {clearOpenExternalCards, externalItemsCard} = await import("./integrations-card.js");
const {activeSourceLabel, hasSourceFilterFields, hideSourceTags, sourceBadge} = await import("./integrations-filter.js");
const {safeExternalUrl} = await import("./integrations-model.js");
const {
  applySavedNav, defaultFilters, extractNav, initialState, isUnfilteredTickets,
  navToHash, parseNavHash, reconcilePendingSourceFilter,
} = await import("./navigation.js");
const {encodeFilter, projectSelector} = await import("./routes.js");
const {ticketSections} = await import("./tickets-view.js");

const manifest = (id, displayName, category, templates, itemSingular, mode = "fixed") => ({
  id, display_name: displayName, category,
  item_noun: {singular: itemSingular, plural: `${itemSingular}s`},
  scope_noun: {singular: "source", plural: "sources"},
  host: {mode}, host_allowlist_templates: templates,
});

const providers = [
  manifest("github", "GitHub", "code_host", ["api.github.com", "github.com"], "issue"),
  manifest("sentry", "Sentry", "error_monitor", ["sentry.io", "*.sentry.io"], "error"),
  manifest("gitea", "Gitea", "code_host", ["{host}"], "issue", "configurable"),
  manifest("example_tracker", "Example Tracker", "issue_tracker", ["tracker.example.test"], "case"),
];

function baseSummary(overrides = {}) {
  return {
    id: "t-1", project_id: "proj-1", key: "SH-212", title: "Crash in puzzle",
    status_id: "st-q", status_name: "Queued", status_category: "queued", readiness: "draft",
    revision: 3, actual_assignee: null, planned_assignee: null, priority: "high", kind: "bug",
    epic_id: null, triage_id: null, archived: false, order: 1, updated_at: "2026-12-26T16:10:00Z",
    tags: [{id: "tag-bug", name: "bug"}, {id: "tag-src", name: "source:github"}],
    ...overrides,
  };
}

function makeRef(overrides = {}) {
  return {
    provider_id: "github", provider_name: "GitHub", category: "code_host",
    external_key: "acme/sudoku#123", short_ref: "#123",
    url: "https://github.com/acme/sudoku/issues/123", relation: "imported",
    normalized_state: "open", state_label: "Open",
    observed_at: "2026-12-26T16:10:00Z", visibility: "public",
    planned: {on_done_text: "Closes issue as completed with a comment when Done.", on_cancel_text: "Comments only when canceled."},
    last_receipt: null,
    ...overrides,
  };
}

test("safeExternalUrl strictly enforces https, provider allowlists, and strict port matching", () => {
  const [gh, sentry, gitea, ex] = providers;
  assert.equal(safeExternalUrl("https://github.com/acme/sudoku/issues/1", gh), "https://github.com/acme/sudoku/issues/1");
  assert.equal(safeExternalUrl("https://us.sentry.io/issues/99/", sentry), "https://us.sentry.io/issues/99/");
  assert.equal(safeExternalUrl("https://git.nalgrove.home.arpa:3000/org/repo/issues/7", gitea, "git.nalgrove.home.arpa:3000"),
    "https://git.nalgrove.home.arpa:3000/org/repo/issues/7");
  assert.equal(safeExternalUrl("https://tracker.example.test/cases/42", ex), "https://tracker.example.test/cases/42");

  for (const bad of [
    "http://github.com/acme/sudoku/issues/1",
    "javascript:alert(1)",
    "data:text/html,<script>alert(1)</script>",
    "https://github.com:8443/acme/sudoku/issues/1",
    "https://evil.example/acme/sudoku/issues/1",
    "https://github.com@evil.example/issues/1",
    "https://github.com.evil.example/issues/1",
    "https://localhost/issues/1",
    "https://github.com/issues/1\nLocation: evil",
  ]) {
    assert.equal(safeExternalUrl(bad, gh), null, `should reject ${bad}`);
  }
  assert.equal(safeExternalUrl("https://github.com/acme/repo/issues/1", null), null);
  assert.equal(safeExternalUrl("https://git.nalgrove.home.arpa:9999/org/repo/issues/7", gitea, "git.nalgrove.home.arpa:3000"), null);
  assert.equal(safeExternalUrl("https://git.nalgrove.home.arpa:3000/org/repo/issues/7", gitea, "git.nalgrove.home.arpa"), null);
});

test("externalItemsCard renders Sentry counts, update-specific failed write-back copy, and focusable <a> data-key", () => {
  const sentryRef = makeRef({
    provider_id: "sentry", provider_name: "Sentry", category: "error_monitor",
    external_key: "SUDOKU-4B", short_ref: "SUDOKU-4B",
    url: "https://us.sentry.io/organizations/acme/issues/44/", visibility: "private",
    state_label: "Unresolved",
    counts: {events: 1204, users: 87, last_seen_at: "2026-12-25T10:00:00Z"},
    planned: {on_done_text: "Resolves the error with a comment.", on_cancel_text: "Comments only."},
    last_receipt: {state: "applied", text: "Resolved with a comment", at: "2026-12-26T17:02:00Z"},
  });
  const detailNodes = ticketDetail({
    summary: baseSummary({tags: [{id: "t1", name: "bug"}, {id: "t2", name: "source:sentry"}]}),
    brief: "Stack trace here", acceptance: [], evidence: null,
    external_refs: [sentryRef], providers,
  }, {open: new Set(), state: new Map(), facetName: () => "", onSection() {}, onMore() {}});

  const fullText = detailNodes.map(n => n?.textContent ?? "").join("\n");
  assert.match(fullText, /1,204 events · 87 users · last seen/);
  assert.match(fullText, /On Done: resolves the error with a comment\./);
  assert.doesNotMatch(fullText, /source:sentry/);

  const cardNode = detailNodes.find(n => n?.classes?.has("ext-card"));
  const link = cardNode.querySelector("A");
  assert.equal(link.dataset.key, "ext-link:sentry:SUDOKU-4B");
  assert.equal(cardNode.querySelector("LI").dataset.key, undefined, "data-key belongs on focusable <a>, not <li>");

  const failCard = externalItemsCard([makeRef({
    provider_id: "example_tracker", provider_name: "Example Tracker <img src=x onerror=alert(1)>",
    category: "issue_tracker", external_key: "EX-99", url: "http://tracker.example.test/cases/99",
    last_receipt: {state: "failed", text: "raw (credential_rejected)", at: "2026-12-26T18:00:00Z", reason_code: "credential_rejected"},
  })], {providers, isOpen: true});
  assert.equal(failCard.querySelectorAll("A").length, 0);
  assert.equal(failCard.querySelectorAll("IMG").length, 0);
  assert.match(failCard.textContent, /Could not update the case\. Example Tracker refused the token\./);
  assert.doesNotMatch(failCard.textContent, /credential_rejected|next check tries again/i);

  const unknownFail = externalItemsCard([makeRef({
    last_receipt: {state: "failed", text: "raw", at: "2026-12-26T18:00:00Z", reason_code: "unexpected_future_err"},
  })], {providers, isOpen: true});
  assert.match(unknownFail.textContent, /Could not update the issue\. Checklist will retry automatically\./);
});

test("multi-item collapse keeps failed items visible, shows per-item observed_at, and preserves open state & focus across refreshes", () => {
  clearOpenExternalCards();
  const refs = [
    makeRef({external_key: "acme/sudoku#1", relation: "imported", observed_at: "2026-12-26T10:00:00Z"}),
    makeRef({external_key: "acme/sudoku#2", relation: "linked", observed_at: "2026-12-25T10:00:00Z"}),
    makeRef({external_key: "acme/sudoku#3", relation: "linked", observed_at: "2026-12-25T10:00:00Z"}),
    makeRef({external_key: "acme/sudoku#4", relation: "linked", observed_at: "2026-12-24T10:00:00Z"}),
    makeRef({
      external_key: "acme/sudoku#5", relation: "linked", observed_at: "2026-12-23T10:00:00Z",
      last_receipt: {state: "failed", text: "raw", at: "2026-12-26T12:00:00Z", reason_code: "provider_unreachable"},
    }),
    makeRef({external_key: "acme/sudoku#6", relation: "linked", observed_at: "2026-12-24T10:00:00Z"}),
  ];
  const host = document.createElement("div");
  const card = externalItemsCard(refs, {providers, isOpen: false, cardKey: "ticket:1"});
  replace(host, [card], {passive: false});
  const details = host.querySelector("DETAILS");
  assert.equal(details.getAttribute("open"), null);
  details.open = true;
  for (const fn of details.listeners.get("toggle") ?? []) fn();
  host.querySelector("A").focus();

  const refreshed = externalItemsCard(refs, {providers, isOpen: false, cardKey: "ticket:1"});
  replace(host, [refreshed], {passive: true});
  assert.equal(host.querySelector("DETAILS").getAttribute("open"), "", "Show N more open state preserved across passive refresh");
  assert.equal(document.activeElement.dataset.key, "ext-link:github:acme/sudoku#1");
  assert.equal(host.querySelectorAll("UL").find(u => !u.classes.has("ext-list-more")).querySelectorAll("LI").length, 4);
  clearOpenExternalCards();
});

test("multi-item open cards show both on_done and on_cancel plans alongside receipts (CL-757 #2)", () => {
  const multiRefs = [
    makeRef({
      provider_id: "github", provider_name: "GitHub", external_key: "acme/sudoku#101", short_ref: "#101",
      planned: {on_done_text: "Closes issue when Done.", on_cancel_text: "Comments only when canceled."},
      last_receipt: {state: "failed", text: "raw", at: "2026-12-26T18:00:00Z", reason_code: "credential_rejected"},
    }),
    makeRef({
      provider_id: "sentry", provider_name: "Sentry", category: "error_monitor",
      external_key: "SUDOKU-9F", short_ref: "SUDOKU-9F", url: "https://us.sentry.io/issues/99/",
      planned: {on_done_text: "Resolves error when Done.", on_cancel_text: "Ignores error when canceled."},
      last_receipt: null,
    }),
  ];
  const openCard = externalItemsCard(multiRefs, {providers, isOpen: true});
  const planTexts = openCard.querySelectorAll("P").filter(p => p.classes.has("ext-plan")).map(p => p.textContent);
  assert.deepEqual(planTexts, [
    "On Done: closes issue.",
    "On cancel: comments only.",
    "On Done: resolves error.",
    "On cancel: ignores error.",
  ]);
  const receipts = openCard.querySelectorAll("P").filter(p => p.classes.has("ext-receipt"));
  assert.equal(receipts.length, 1);
  assert.match(receipts[0].textContent, /Could not update the issue\. GitHub refused the token\./);

  const closedCard = externalItemsCard(multiRefs, {providers, isOpen: false});
  assert.equal(closedCard.querySelectorAll("P").filter(p => p.classes.has("ext-plan")).length, 0);
  assert.equal(closedCard.querySelectorAll("P").filter(p => p.classes.has("ext-receipt")).length, 1);
});

test("4th registered error_monitor provider uses registry category glyph and resolve planned action over item fallback", () => {
  const acmeMonitor = manifest("acme_errors", "Acme Errors", "error_monitor", ["errors.acme.test"], "crash");
  const card = externalItemsCard([makeRef({
    provider_id: "acme_errors", provider_name: "acme_errors", category: "issue_tracker",
    external_key: "ACME-404", short_ref: "ACME-404",
    url: "https://errors.acme.test/acme/mobile/404", state_label: "Unresolved",
    planned: {on_done_text: "Resolve crash with a note", on_cancel_text: "Leave crash unchanged"},
    last_receipt: null,
  })], {providers: [...providers, acmeMonitor], isOpen: true});
  const providerSpan = card.querySelectorAll("SPAN").find(s => s.classes.has("ext-provider"));
  assert.equal(providerSpan.querySelectorAll("RECT").length, 0, "must not render issue_tracker board rect glyph");
  const path = providerSpan.querySelector("PATH");
  assert.equal(path.getAttribute("d"), "M1.5 8h2.6l1.5-4 2.4 8 1.9-5.5L11.4 8h3.1", "renders error_monitor pulse glyph");
  assert.match(card.textContent, /Acme Errors/);
  assert.match(card.textContent, /On Done: resolve crash with a note\./);
  assert.equal(card.querySelector("A").getAttribute("href"), "https://errors.acme.test/acme/mobile/404");
});

test("ticket list badge truncates cleanly, hides source:* tags, and live delta falls back when source filter fields are missing", () => {
  assert.deepEqual(hideSourceTags([{name: "bug"}, {name: "source:github"}], true).map(t => t.name), ["bug"]);
  const okTicket = baseSummary({
    id: "t-ok",
    source: {
      provider_id: "github", provider_name: "GitHub", category: "code_host", normalized_state: "open",
      short_ref: "#123", external_key: "acme/sudoku#123", state_label: "Open", more_count: 0, update_failed: false,
    },
  });
  const sparseTicket = baseSummary({
    id: "t-sparse",
    source: {provider_name: "GitHub", category: "code_host", short_ref: "#99", external_key: "acme/sudoku#99", state_label: "Open", more_count: 0, update_failed: false},
  });
  const page = {
    kind: "tickets",
    data: {
      tickets_page: {
        counts: {matched: "1", scoped: "1", categories: [{category: "queued", count: "1"}]},
        has_more: false, next_cursor: null, facets: {statuses: [], tags: [], epics: [], triages: []},
        units: [{kind: "ticket", ticket: okTicket}],
      },
    },
  };
  const nodes = ticketSections(page.data, {
    selected: null, expanded: new Set(), group: "status", statusFilter: "all",
    showProject: false, projectName: () => "", onSelect() {}, onToggle() {},
  });
  assert.ok(nodes.flatMap(n => n.querySelectorAll("SPAN")).some(s => s.classes.has("ext-row-badge-text")));
  assert.equal(sourceBadge(null), null);

  const filter = {...defaultFilters(), source_provider: "github", external_state: "open"};
  assert.equal(hasSourceFilterFields(okTicket, filter), true);
  assert.equal(hasSourceFilterFields(sparseTicket, filter), false);
  const deltaMap = new Map([[projectSelector("proj-1"), new Map([["t-ok", "2"]])]]);
  const baseState = {projects: [{id: "proj-1", selector: projectSelector("proj-1")}], surface: "project", project: "proj-1", expanded: new Set(), filters: filter};
  assert.ok(resolveDeltaUpdates(deltaMap, page, baseState), "delta patches when rows have provider_id and normalized_state");
  const sparsePage = {...page, data: {...page.data, tickets_page: {...page.data.tickets_page, units: [{kind: "ticket", ticket: sparseTicket}]}}};
  assert.equal(resolveDeltaUpdates(deltaMap, sparsePage, baseState), null, "falls back to full reload when row lacks source filter fields");
});

test("sources facet persists across cache merges/fetchProjectFacets and restored source filters wait for server support", async () => {
  const facets = {statuses: [], tags: [], epics: [], triages: [], sources: [{id: "github", name: "GitHub", count: 4}]};
  const merged = mergeFacets(facets, {statuses: [], tags: [], epics: [], triages: []});
  assert.deepEqual(merged.sources, facets.sources, "facets=none preserves cached sources facet");
  assert.equal("sources" in mergeFacets({statuses: [], tags: [], epics: [], triages: []}, {statuses: [], tags: [], epics: [], triages: []}), false);

  const facetCache = new Map();
  const cachedPage = cachePageFacets(facetCache, "proj-1", {kind: "tickets", data: {tickets_page: {facets}}});
  assert.deepEqual(cachedPage.data.tickets_page.facets.sources, facets.sources);
  const hydrated = await fetchProjectFacets({
    async json(path) {
      if (path.includes("taxonomy")) return {data: {item: {statuses: [], tags: []}}};
      return {data: {rows: []}};
    },
  }, "proj-1", new AbortController().signal, facetCache.get("proj-1"));
  assert.deepEqual(hydrated.sources, facets.sources, "fetchProjectFacets never wipes sources");

  // Restored bookmark holds source filter until server confirms sources facet.
  const activeFilters = {...defaultFilters(), source_provider: "github", external_state: "open"};
  const hash = navToHash(extractNav({...initialState(), filters: activeFilters}));
  const olderState = initialState();
  applySavedNav(olderState, parseNavHash(hash), [{id: "proj-1", name: "Sudoku Haven"}]);
  assert.equal(olderState.filters.source_provider, "", "held before first read so older server never gets 400");
  assert.equal("source_provider" in JSON.parse(Buffer.from(encodeFilter(olderState.filters), "base64url").toString("utf8")).view, false);
  assert.equal(reconcilePendingSourceFilter(olderState, {statuses: [], tags: [], epics: [], triages: []}), false);
  assert.equal(olderState.pendingSourceFilter, null, "dropped on older server without sources facet");

  const newerState = initialState();
  applySavedNav(newerState, parseNavHash(hash), [{id: "proj-1", name: "Sudoku Haven"}]);
  assert.equal(reconcilePendingSourceFilter(newerState, facets), true);
  assert.equal(newerState.filters.source_provider, "github");
  assert.equal(newerState.filters.external_state, "open");
  assert.equal(isUnfilteredTickets(newerState.filters), false);
  assert.equal(activeSourceLabel(newerState.filters, facets), "Source: GitHub · Open");
  const bar = ticketToolbar(newerState.filters, facets, () => {});
  assert.match(bar.textContent, /Source: GitHub · Open/);
  assert.equal(ticketMatchesFilters(baseSummary({source: {provider_id: "github", normalized_state: "open"}}), newerState.filters), true);
});
