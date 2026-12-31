const validSurfaces = new Set(["overview", "all", "inbox", "agents", "activity", "integrations", "project"]);
const validTabs = new Set(["tickets", "epics", "media", "info"]);
const validGroups = new Set(["status", "epic", "none"]);
const validOrders = new Set(["manual", "priority", "updated_desc"]);
const validStatuses = new Set(["all", "active", "review", "ready", "queued", "blocked", "parked", "draft", "done", "canceled"]);
const validViews = new Set(["cards", "directions", "list"]);
const validInboxStatuses = new Set(["open", "snoozed", "answered", "all"]);
const validExternalStates = new Set(["", "open", "closed", "update_failed"]);
const providerSlug = /^[a-z0-9][a-z0-9_-]{0,63}$/;

export function defaultFilters() {
  return {
    text: "", assignee: "", status: "all", tag: "", epic: "", triage: "",
    source_provider: "", external_state: "", group: "status", order: "manual", archived: false,
  };
}

export function isUnfilteredTickets(filters) {
  if (!filters) return true;
  const active = [
    filters.text, filters.assignee, filters.planned_assignee, filters.actual_assignee,
    filters.tag, filters.tag_ids?.length, filters.epic, filters.epic_id,
    filters.triage, filters.triage_id, filters.source_provider, filters.external_state,
    filters.archived, filters.trash, filters.surface && filters.surface !== "tickets",
  ];
  return (!filters.status || filters.status === "all") && active.every(value => !value);
}

function allowSourceProvider(value) {
  if (typeof value !== "string" || !value) return "";
  return value === "none" || providerSlug.test(value) ? value : "";
}

function allow(set, value, fallback) {
  return set.has(value) ? value : fallback;
}

function setNonDefault(target, entries) {
  for (const [key, value, fallback] of entries) {
    if (value && value !== fallback) target[key] = value;
  }
}

/** The place that a state shows: a general one or a tab of a project, with its filters. */
export const placeOf = ({surface, project, tab, filters, inbox}) => JSON.stringify([surface, surface === "project" ? [project, tab] : null, surface === "inbox" ? inbox : filters]);

/** Extract only non-sensitive UI navigation coordinates (never credentials, page data, cursors or search text). */
export function extractNav(state) {
  const nav = {surface: state.surface};
  if (state.surface === "project" && state.project) {
    nav.project = state.project;
    setNonDefault(nav, [["tab", state.tab, "tickets"]]);
    if (state.tab === "media") setNonDefault(nav, [["round", state.round, ""], ["item", state.item, ""], ["view", state.view, "cards"]]);
  }
  if (state.surface === "all" || state.surface === "project") {
    const status = allow(validStatuses, state.filters.status, "all");
    const pending = state.pendingSourceFilter;
    const {source_provider: sourceProvider, external_state: externalState} = sourceFilters(pending ?? state.filters);
    setNonDefault(nav, [
      ["group", state.filters.group, "status"], ["order", state.filters.order, "manual"], ["status", status, "all"],
      ["source_provider", sourceProvider, ""], ["external_state", externalState, ""],
    ]);
    if (state.filters.archived) nav.archived = true;
  }
  if (state.surface === "inbox") {
    setNonDefault(nav, [["inbox_status", state.inbox.status, "open"], ["inbox_project", state.inbox.project, ""]]);
  }
  return nav;
}

export function navToHash(nav) {
  const params = new URLSearchParams();
  const pairs = nav.surface === "project" && nav.project
    ? [["project", nav.project], ["tab", nav.tab], ["round", nav.round], ["item", nav.item], ["view", nav.view]]
    : [["surface", nav.surface]];
  pairs.push(["group", nav.group], ["order", nav.order], ["status", nav.status],
    ["source_provider", nav.source_provider], ["external_state", nav.external_state],
    ["archived", nav.archived ? "1" : null], ["inbox_status", nav.inbox_status], ["inbox_project", nav.inbox_project]);
  for (const [key, value] of pairs) if (value) params.set(key, value);
  const text = params.toString();
  return text ? `#${text}` : "";
}

/** The round, the item and the view of Media review that a link or a press asks for. Without them the page opens the first round that waits. */
export const mediaPlace = nav => ({round: nav.round || null, item: (nav.round && nav.item) || null, view: allow(validViews, nav.view, "cards")});

export function parseNavHash(hash) {
  const raw = typeof hash === "string" ? hash.replace(/^#/, "") : "";
  if (!raw) return null;
  const params = new URLSearchParams(raw);
  const pick = (key, fallback) => params.get(key) ?? fallback;
  const project = params.get("project") || null;
  return {
    surface: project ? "project" : pick("surface", "all"),
    project,
    tab: pick("tab", "tickets"),
    ...mediaPlace(Object.fromEntries(params)),
    group: pick("group", "status"),
    order: pick("order", "manual"),
    status: pick("status", "all"),
    source_provider: pick("source_provider", ""),
    external_state: pick("external_state", ""),
    archived: params.get("archived") === "1",
    inbox_status: pick("inbox_status", "open"),
    inbox_project: pick("inbox_project", ""),
  };
}

export function sourceFilters(saved) {
  const provider = allowSourceProvider(saved.source_provider);
  const external = provider && provider !== "none" ? allow(validExternalStates, saved.external_state, "") : "";
  return {source_provider: provider, external_state: external};
}

export function restoreSourceFilters(state, saved) {
  const filters = sourceFilters(saved);
  const applyNow = state.sourcesFacetSupported === true;
  state.pendingSourceFilter = filters.source_provider && !applyNow ? filters : null;
  return applyNow ? filters : {source_provider: "", external_state: ""};
}

export function applySavedNav(state, saved, projects) {
  if (!saved || typeof saved !== "object") return false;
  const granted = id => typeof id === "string" && projects.some(project => project.id === id);
  const project = saved.surface === "project" && granted(saved.project) ? saved.project : null;
  state.surface = saved.surface === "project" ? (project ? "project" : "all") : allow(validSurfaces, saved.surface, "all");
  state.project = project;
  state.tab = project ? allow(validTabs, saved.tab, "tickets") : "tickets";
  Object.assign(state, mediaPlace(state.tab === "media" ? saved : {}));
  state.filters = {
    ...defaultFilters(),
    ...restoreSourceFilters(state, saved),
    group: allow(validGroups, saved.group, "status"),
    order: allow(validOrders, saved.order, "manual"),
    status: allow(validStatuses, saved.status, "all"),
    archived: saved.archived === true,
  };
  state.inbox = {status: allow(validInboxStatuses, saved.inbox_status, "open"), project: granted(saved.inbox_project) ? saved.inbox_project : "", text: ""};
  return true;
}

/** Resolve any held bookmark source filter once a ticket page reveals whether the server returns `sources`. */
export function reconcilePendingSourceFilter(state, facets) {
  const supported = Array.isArray(facets?.sources);
  state.sourcesFacetSupported = supported;
  const pending = state.pendingSourceFilter;
  state.pendingSourceFilter = null;
  if (!supported) {
    state.filters = {...state.filters, source_provider: "", external_state: ""};
    return false;
  }
  if (!pending?.source_provider) return false;
  const validChoice = pending.source_provider === "none" || facets.sources.some(item => item.id === pending.source_provider);
  if (!validChoice) return false;
  state.filters = {...state.filters, source_provider: pending.source_provider, external_state: pending.external_state || ""};
  return true;
}

export function initialState() {
  return {
    projects: [],
    surface: "all",
    project: null,
    overviewProject: null,
    agentProject: null,
    tab: "tickets",
    ...mediaPlace({}),
    filters: defaultFilters(),
    inbox: {status: "open", project: "", text: ""},
    selected: null,
    expanded: new Set(),
    sessions: new Map(),
    icons: new Map(),
    reviews: new Map(),
    hasIntegrations: false,
    integrationsSupported: null,
    sourcesFacetSupported: null,
    pendingSourceFilter: null,
  };
}

/** Restore a changed hash only if it names a new location that the reader can still open. */
export function changedLocation(state, hash) {
  const parsed = parseNavHash(hash);
  if (!parsed || !state.projects.length) return null;
  const next = initialState();
  applySavedNav(next, parsed, state.projects);
  return JSON.stringify(extractNav(next)) === JSON.stringify(extractNav(state)) ? null : next;
}
