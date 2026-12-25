const encoder = new TextEncoder();
const textLimit = 4000;
const pathSafe = /^[A-Za-z0-9_~!$&'()+,;=:@.-]$/;

const pageLimit = "50";

/** Canonical browser project selector: `p1_` and the lowercase hex of the UTF-8 ID. */
export function projectSelector(id) {
  return `p1_${[...encoder.encode(id)].map(byte => byte.toString(16).padStart(2, "0")).join("")}`;
}

function escape(character) {
  if (pathSafe.test(character)) return character;
  if (character === " ") return "%20";
  const bytes = encoder.encode(character);
  if (bytes.length < 2) throw new Error("Checklist identifier cannot appear in a path");
  return [...bytes].map(byte => `%${byte.toString(16).toUpperCase()}`).join("");
}

/** Encode one validated ID as a path segment that the server's closed path grammar accepts. */
export function segment(id) {
  if (typeof id !== "string" || !id || id === "." || id === ".." || /\p{Cc}/u.test(id)) {
    throw new Error("Invalid Checklist identifier");
  }
  return [...id].map(escape).join("");
}

/** Clamp search text to 4,000 UTF-8 bytes without splitting a character. */
export function clampText(text) {
  let bytes = 0;
  let output = "";
  for (const character of text.replaceAll("\0", "")) {
    bytes += encoder.encode(character).byteLength;
    if (bytes > textLimit) break;
    output += character;
  }
  return output;
}

function base64url(bytes) {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
}

/** Composite key for one project-scoped ID. Triage, Epic and ticket IDs repeat across projects. */
export function scopedKey(project, id) {
  return JSON.stringify([project ?? "", id ?? ""]);
}

/** The [project, id] pair of a composite key, or null when `key` is not one. */
export function scopedParts(key) {
  try {
    const parts = JSON.parse(key);
    return Array.isArray(parts) && parts.length === 2 && parts.every(part => typeof part === "string") ? parts : null;
  } catch {
    return null;
  }
}

const optionalFacets = ["tag_ids", "tag_mode", "planned_assignee", "actual_assignee", "epic_id", "triage_id"];

/** Encode the closed v1 ticket view with the server's field order and no padding. */
export function encodeFilter(filters) {
  const status = scopedParts(filters.status)?.[1] || filters.status || "all";
  const view = {
    surface: filters.archived ? "archived" : "tickets",
    status_filter: status,
    tag_filter: "all",
    group_by: filters.group || "status",
    order_by: filters.order || "manual",
  };
  const facets = facetValues(filters);
  for (const key of optionalFacets) if (facets[key] !== undefined) view[key] = facets[key];
  return base64url(encoder.encode(JSON.stringify({view})));
}

function facetValues(filters) {
  const tag = scopedParts(filters.tag)?.[1] || filters.tag || undefined;
  return {
    tag_ids: tag ? [tag] : undefined,
    tag_mode: tag ? "any" : undefined,
    actual_assignee: clampText(filters.assignee ?? "") || undefined,
    epic_id: scopedParts(filters.epic)?.[1] || undefined,
    triage_id: scopedParts(filters.triage)?.[1] || undefined,
  };
}

function query(values) {
  const search = new URLSearchParams();
  for (const [key, value] of Object.entries(values)) {
    if (value !== undefined && value !== null && value !== "") search.set(key, value);
  }
  const text = search.toString();
  return text ? `?${text}` : "";
}

function ticketQuery(filters, cursor, options = null) {
  return query({
    limit: pageLimit,
    cursor,
    text: clampText(filters.text ?? ""),
    filter: encodeFilter(filters),
    facets: options?.facets === "none" ? "none" : null,
  });
}

function deltaQuery(ids, filters) {
  return query({ids: ids.join(","), facets: "none", filter: encodeFilter(filters ?? {})});
}

function projectPath(project, rest = "") {
  return `/v1/projects/${projectSelector(project)}${rest}`;
}

export const paths = {
  allTickets: (filters, cursor, options) => `/v1/tickets${ticketQuery(filters, cursor, options)}`,
  tickets: (project, filters, cursor, options) => projectPath(project, `/tickets${ticketQuery(filters, cursor, options)}`),
  ticketDelta: (project, ids, filters) => projectPath(project, `/tickets${deltaQuery(ids, filters)}`),
  allTicketDelta: (ids, filters) => `/v1/tickets${deltaQuery(ids, filters)}`,
  triages: (project, cursor) => projectPath(project, `/triages${query({limit: pageLimit, cursor})}`),
  triage: (project, triage, cursor) => projectPath(project, `/triages${query({limit: pageLimit, cursor, triage_id: triage})}`),
  epics: (project, cursor) => projectPath(project, `/epics${query({limit: pageLimit, cursor})}`),
  project: project => projectPath(project),
  policy: project => projectPath(project, "/policy"),
  taxonomy: project => projectPath(project, "/taxonomy"),
  ticket: (project, ticket) => projectPath(project, `/tickets/${segment(ticket)}`),
  section: (project, ticket, section, cursor) =>
    projectPath(project, `/tickets/${segment(ticket)}/${section}${query({limit: pageLimit, cursor})}`),
  history: (project, ticket, cursor) => projectPath(project, `/history${query({task_id: ticket, limit: pageLimit, cursor})}`),
  inbox: (filters, cursor) => `/v1/workspace${query({
    surface: "requests",
    project_id: filters.project ? projectSelector(filters.project) : null,
    owner_inbox_status: filters.status || null,
    text: clampText(filters.text ?? ""),
    limit: pageLimit,
    cursor,
  })}`,
  mediaReviews: (project, cursor) => `/v1/workspace${query({surface: "requests", project_id: projectSelector(project), owner_inbox_kind: "media", limit: pageLimit, cursor})}`,
  request: (project, request) => projectPath(project, `/requests/${segment(request)}`),
  roster: cursor => `/v1/agents/roster${query({limit: pageLimit, cursor})}`,
  agents: (project, machine, cursor) =>
    `/v1/agents${query({project_id: projectSelector(project), machine_id: machine, limit: pageLimit, cursor})}`,
  received: (project, session, cursor) =>
    `/v1/agents/${segment(session)}/received${query({project_id: projectSelector(project), limit: pageLimit, cursor})}`,
  message: (project, session, message) =>
    `/v1/agents/${segment(session)}/received${query({project_id: projectSelector(project), message_id: message})}`,
};

const selectorShape = /^p1_(?:[0-9a-f]{2}){1,512}$/;
const versionShape = /^[1-9][0-9]{0,18}$/;
const digestShape = /^[0-9a-f]{64}$/;
const maxVersion = 9223372036854775807n;
const strictUtf8 = new TextDecoder("utf-8", {fatal: true, ignoreBOM: true});
const representations = new Set(["preview", "original"]);

/** True only for `p1_` plus the lowercase hex of a valid UTF-8 identifier of at most 512 bytes without controls. */
export function canonicalSelector(selector) {
  if (typeof selector !== "string" || !selectorShape.test(selector)) return false;
  const bytes = Uint8Array.from(selector.slice(3).match(/../g), pair => Number.parseInt(pair, 16));
  try {
    return !/\p{Cc}/u.test(strictUtf8.decode(bytes));
  } catch {
    return false;
  }
}

function mediaSegment(id) {
  if (typeof id !== "string" || encoder.encode(id).byteLength > 512) throw new Error("Invalid Checklist identifier");
  return segment(id);
}

/** The exact object query: positive decimal version, lowercase SHA-256 and the optional download flag. */
function exactQuery({version, sha256}, download) {
  if (typeof version !== "string" || !versionShape.test(version) || BigInt(version) > maxVersion) {
    throw new Error("Invalid object version");
  }
  if (typeof sha256 !== "string" || !digestShape.test(sha256)) throw new Error("Invalid SHA-256 digest");
  return `?object_version=${version}&sha256=${sha256}${download ? "&download=1" : ""}`;
}

function mediaPath(target, parts, download) {
  if (!canonicalSelector(target.selector)) throw new Error("Invalid project selector");
  const query = exactQuery(target, download);
  return `/v1/web/projects/${target.selector}/${parts.join("/")}${query}`;
}

/** Same-origin managed byte paths (Milestone 3). Each builder throws on any non-canonical input. */
export const mediaPaths = {
  attachment(target, download = false) {
    if (!representations.has(target.representation)) throw new Error("Invalid attachment representation");
    return mediaPath(target, ["tickets", mediaSegment(target.ticket), "attachments", mediaSegment(target.attachment),
      target.representation], download);
  },
  original(target, download = false) {
    const ids = [target.round, target.item, target.target, target.reference].map(mediaSegment);
    return mediaPath(target, ["media", ...ids], download);
  },
  icon: target => mediaPath(target, ["icon", mediaSegment(target.object)], false),
};

const ticketClasses = ["tickets", "triages", "epics", "taxonomy"];
const routeTable = [
  [/^\/v1\/tickets$/, ticketClasses, "tickets_read"],
  [/^\/v1\/workspace$/, ["needs_you"], "needs_you_read"],
  [/^\/v1\/agents(\/roster)?$/, ["agents"], "agents_read"],
  [/^\/v1\/agents\/[^/]+\/received$/, ["received"], "agents_read"],
  [/^\/v1\/projects\/[^/]+\/tickets$/, ticketClasses, "tickets_read"],
  [/^\/v1\/projects\/[^/]+\/triages$/, ["tickets", "triages"], "tickets_read"],
  [/^\/v1\/projects\/[^/]+\/epics$/, ["tickets", "epics"], "epics_read"],
  [/^\/v1\/projects\/[^/]+$/, ["projects"], "projects_read"],
  [/^\/v1\/projects\/[^/]+\/policy$/, ["policy"], "projects_read"],
  [/^\/v1\/projects\/[^/]+\/taxonomy$/, ["taxonomy"], "projects_read"],
  [/^\/v1\/projects\/[^/]+\/history$/, ["tickets", "received", "history"], "ticket_detail_read"],
  [/^\/v1\/projects\/[^/]+\/tickets\/[^/]+(\/[a-z]+)?$/, ["tickets", "taxonomy"], "ticket_detail_read"],
  [/^\/v1\/projects\/[^/]+\/requests\/[^/]+$/, ["needs_you"], "needs_you_read"],
];

/** Describe a read path: its project selector (or null), projection classes and capability. */
export function describe(path) {
  const url = new URL(path, "https://checklist.invalid");
  const match = routeTable.find(([pattern]) => pattern.test(url.pathname));
  if (!match) return null;
  const project = url.pathname.match(/^\/v1\/projects\/([^/]+)/)?.[1] ?? url.searchParams.get("project_id");
  return {project, classes: match[1], capability: match[2]};
}

/** Normalize a read path: sorted query keys so equivalent reads share one cache key. */
export function normalize(path) {
  const url = new URL(path, "https://checklist.invalid");
  url.searchParams.sort();
  return `${url.pathname}${url.search}`;
}

/** ETag-cacheable projections exclude session, events, request forms, full messages and row deltas. */
export function cacheable(path) {
  const url = new URL(path, "https://checklist.invalid");
  if (["/v1/web/session", "/v1/events", "/v1/projects", "/v1/workspace/bootstrap"].includes(url.pathname)) return false;
  if (/^\/v1\/projects\/[^/]+\/requests\//.test(url.pathname)) return false;
  return !url.searchParams.has("message_id") && !url.searchParams.has("ids") && describe(path) !== null;
}

const validSurfaces = new Set(["all", "inbox", "agents", "project"]);
const validTabs = new Set(["tickets", "epics", "media", "info"]);
const validGroups = new Set(["status", "epic", "none"]);
const validOrders = new Set(["manual", "priority", "updated_desc"]);
const validStatuses = new Set(["all", "active", "review", "ready", "queued", "blocked", "parked", "draft", "done", "canceled"]);
const validInboxStatuses = new Set(["open", "snoozed", "answered", "all"]);

export function defaultFilters() {
  return {text: "", assignee: "", status: "all", tag: "", epic: "", triage: "", group: "status", order: "manual", archived: false};
}

export function isUnfilteredTickets(filters) {
  const active = [filters.text, filters.assignee, filters.tag, filters.epic, filters.triage, filters.archived];
  return (!filters.status || filters.status === "all") && active.every(value => !value);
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
  }
  if (state.surface === "all" || state.surface === "project") {
    const status = allow(validStatuses, state.filters.status, "all");
    setNonDefault(nav, [["group", state.filters.group, "status"], ["order", state.filters.order, "manual"], ["status", status, "all"]]);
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
    ? [["project", nav.project], ["tab", nav.tab]]
    : [["surface", nav.surface !== "all" ? nav.surface : null]];
  pairs.push(["group", nav.group], ["order", nav.order], ["status", nav.status],
    ["archived", nav.archived ? "1" : null], ["inbox_status", nav.inbox_status], ["inbox_project", nav.inbox_project]);
  for (const [key, value] of pairs) if (value) params.set(key, value);
  const text = params.toString();
  return text ? `#${text}` : "";
}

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
    group: pick("group", "status"),
    order: pick("order", "manual"),
    status: pick("status", "all"),
    archived: params.get("archived") === "1",
    inbox_status: pick("inbox_status", "open"),
    inbox_project: pick("inbox_project", ""),
  };
}

export function applySavedNav(state, saved, projects) {
  if (!saved || typeof saved !== "object") return false;
  const granted = id => typeof id === "string" && projects.some(project => project.id === id);
  const project = saved.surface === "project" && granted(saved.project) ? saved.project : null;
  state.surface = saved.surface === "project" ? (project ? "project" : "all") : allow(validSurfaces, saved.surface, "all");
  state.project = project;
  state.tab = project ? allow(validTabs, saved.tab, "tickets") : "tickets";
  state.filters = {
    ...defaultFilters(),
    group: allow(validGroups, saved.group, "status"),
    order: allow(validOrders, saved.order, "manual"),
    status: allow(validStatuses, saved.status, "all"),
    archived: saved.archived === true,
  };
  state.inbox = {status: allow(validInboxStatuses, saved.inbox_status, "open"), project: granted(saved.inbox_project) ? saved.inbox_project : "", text: ""};
  return true;
}
