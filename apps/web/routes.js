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

/** Whether a value from outside can be an ID in a path: what `segment` takes, and not longer than the server allows. */
export function isIdentifier(value) {
  try { return value.isWellFormed() && encoder.encode(value).byteLength <= 512 && segment(value) !== ""; } catch { return false; }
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

export function base64url(bytes) {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
}

/** Composite key for one project-scoped ID. Triage, Epic and ticket IDs repeat across projects. */
export function scopedKey(project, id) {
  return JSON.stringify([project ?? "", id ?? ""]);
}

/** Stable list/selection key for one project-scoped Needs You or Media review request row. */
export const requestKey = row => `request:${scopedKey(row.project_id, row.id)}`;

/** The [project, id] pair of a composite key, or null when `key` is not one. */
export function scopedParts(key) {
  try {
    const parts = JSON.parse(key);
    return Array.isArray(parts) && parts.length === 2 && parts.every(part => typeof part === "string") ? parts : null;
  } catch {
    return null;
  }
}

const optionalFacets = ["tag_ids", "tag_mode", "planned_assignee", "actual_assignee", "epic_id", "triage_id", "source_provider", "external_state"];

/** Encode the closed v1 ticket view with the server's field order and no padding. */
export function encodeFilter(filters) {
  const status = scopedParts(filters.status)?.[1] || filters.status || "all";
  const view = {
    surface: filters.surface === "trash" || filters.trash ? "trash" : filters.archived ? "archived" : "tickets",
    status_filter: status,
    tag_filter: "all",
    group_by: filters.group || "status",
    order_by: filters.order || "manual",
  };
  const facets = facetValues(filters);
  for (const key of optionalFacets) if (facets[key] !== undefined) view[key] = facets[key];
  return base64url(encoder.encode(JSON.stringify({view})));
}

function sourceFacet(filters) {
  const provider = filters.source_provider || undefined;
  const state = provider && provider !== "none" ? (filters.external_state || undefined) : undefined;
  return {source_provider: provider, external_state: state};
}

function tagFacet(filters) {
  if (Array.isArray(filters.tag_ids) && filters.tag_ids.length) {
    const ids = [...new Set(filters.tag_ids.map(item => scopedParts(item)?.[1] || item).filter(Boolean))];
    return ids.length ? {tag_ids: ids, tag_mode: filters.tag_mode || "any"} : {};
  }
  const tag = scopedParts(filters.tag)?.[1] || filters.tag || undefined;
  return tag ? {tag_ids: [tag], tag_mode: filters.tag_mode || "any"} : {};
}

function facetValues(filters) {
  return {
    ...tagFacet(filters),
    planned_assignee: clampText(filters.planned_assignee ?? "") || undefined,
    actual_assignee: clampText(filters.actual_assignee ?? filters.assignee ?? "") || undefined,
    epic_id: scopedParts(filters.epic)?.[1] || filters.epic_id || undefined,
    triage_id: scopedParts(filters.triage)?.[1] || filters.triage_id || undefined,
    ...sourceFacet(filters),
  };
}

export function query(values) {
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

export function projectPath(project, rest = "") {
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
  projectInfo: project => projectPath(project, "?view=info"),
  policy: project => projectPath(project, "/policy"),
  taxonomy: project => projectPath(project, "/taxonomy"),
  ticket: (project, ticket) => projectPath(project, `/tickets/${segment(ticket)}`),
  section: (project, ticket, section, cursor) =>
    projectPath(project, `/tickets/${segment(ticket)}/${section}${query({limit: pageLimit, cursor})}`),
  history: (project, ticket, cursor) => projectPath(project, `/history${query({task_id: ticket, limit: pageLimit, cursor})}`),
  inbox: (filters, cursor, limit = pageLimit) => `/v1/workspace${query({
    surface: "requests",
    project_id: filters.project ? projectSelector(filters.project) : null,
    owner_inbox_status: filters.status || null,
    text: clampText(filters.text ?? ""),
    limit,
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
  activity: ({project_id, text, limit, cursor} = {}) => `/v1/workspace/activity${query({
    project_id: project_id ? projectSelector(project_id) : null,
    text: clampText(text ?? ""),
    limit: limit ? String(limit) : null,
    cursor,
  })}`,
  overview: ({surface = "overview", project_id, since, limit, cursor} = {}) => `/v1/workspace/overview${query({
    surface,
    project_id: project_id ? projectSelector(project_id) : null,
    since,
    limit: limit ? String(limit) : null,
    cursor,
  })}`,
  overviewSummary: ({project_id, text, limit, cursor} = {}) => `/v1/workspace/overview/summary${query({
    project_id: project_id ? projectSelector(project_id) : null,
    text: clampText(text ?? ""),
    limit: limit ? String(limit) : null,
    cursor,
  })}`,
  integrations: (cursor, limit = 50) =>
    `/v1/integrations${query({limit: String(Math.max(1, Math.min(50, Number(limit) || 50))), cursor})}`,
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

const ticketClasses = ["tickets", "triages", "epics", "taxonomy", "integration"];
const routeTable = [
  [/^\/v1\/tickets$/, ticketClasses, "tickets_read"],
  [/^\/v1\/integrations$/, ["integration", "integrations"], "projects_read"],
  [/^\/v1\/workspace$/, ["needs_you"], "needs_you_read"],
  [/^\/v1\/workspace\/activity$/, ["history", "tickets", "received"], "ticket_detail_read"],
  [/^\/v1\/workspace\/overview$/, ["projects", "tickets", "triages", "epics", "needs_you"], "projects_read"],
  [/^\/v1\/workspace\/overview\/summary$/, ["tickets", "needs_you"], "projects_read"],
  [/^\/v1\/agents(\/roster)?$/, ["agents"], "agents_read"],
  [/^\/v1\/agents\/[^/]+\/received$/, ["received"], "agents_read"],
  [/^\/v1\/projects\/[^/]+\/tickets$/, ticketClasses, "tickets_read"],
  [/^\/v1\/projects\/[^/]+\/triages$/, ["tickets", "triages"], "tickets_read"],
  [/^\/v1\/projects\/[^/]+\/epics$/, ["tickets", "epics"], "epics_read"],
  [/^\/v1\/projects\/[^/]+$/, ["projects"], "projects_read"],
  [/^\/v1\/projects\/[^/]+\/policy$/, ["policy"], "projects_read"],
  [/^\/v1\/projects\/[^/]+\/taxonomy$/, ["taxonomy"], "projects_read"],
  [/^\/v1\/projects\/[^/]+\/history$/, ["tickets", "received", "history"], "ticket_detail_read"],
  [/^\/v1\/projects\/[^/]+\/tickets\/[^/]+(\/(attempts|review|relations|attachments))?$/, ["tickets", "taxonomy", "integration"], "ticket_detail_read"],
  [/^\/v1\/projects\/[^/]+\/requests\/[^/]+(\/answers)?$/, ["needs_you", "tickets", "agents"], "needs_you_read"],
  [/^\/v1\/projects\/[^/]+\/requests\/[^/]+\/files$/, ["needs_you", "tickets"], "ticket_detail_read"],
  [/^\/v1\/projects\/[^/]+\/requests\/[^/]+\/recipients$/, ["needs_you", "agents"], "needs_you_read"],
  [/^\/v1\/projects\/[^/]+\/media\/(types|rounds(\/[^/]+(\/counts|\/items(\/[^/]+(\/examples)?)?)?)?)$/, ["media"], "media_read"],
];

/** Closed table of the eleven ticket-detail/group read routes for routing, caching and decoders. */
export const ticketRouteSpecs = [
  {pattern: /^\/v1\/projects\/[^/]+\/triages\/[^/]+\/stays$/, classes: ["tickets", "triages"], capability: "tickets_read", cacheable: true, decoder: "decodeTriageStays"},
  {pattern: /^\/v1\/projects\/[^/]+\/triages\/[^/]+\/batches$/, classes: ["tickets", "triages"], capability: "ticket_detail_read", cacheable: true, decoder: "decodeTriageBatches"},
  {pattern: /^\/v1\/projects\/[^/]+\/batches\/[^/]+$/, classes: ["tickets", "triages"], capability: "ticket_detail_read", cacheable: true, decoder: "decodeBatchDetail"},
  {pattern: /^\/v1\/projects\/[^/]+\/tickets\/[^/]+\/requests$/, classes: ["tickets", "needs_you"], capability: "needs_you_read", capabilities: ["ticket_detail_read", "needs_you_read"], cacheable: true, decoder: "decodeTicketRequests"},
  {pattern: /^\/v1\/projects\/[^/]+\/tickets\/[^/]+\/health$/, classes: ["tickets", "projects", "agents"], capability: "ticket_detail_read", cacheable: true, decoder: "decodeTicketHealth"},
  {pattern: /^\/v1\/projects\/[^/]+\/tickets\/[^/]+\/earlier-files$/, classes: ["tickets"], capability: "ticket_detail_read", cacheable: true, decoder: "decodeEarlierFiles"},
  {pattern: /^\/v1\/projects\/[^/]+\/tickets\/[^/]+\/sources$/, classes: ["tickets"], capability: "ticket_detail_read", cacheable: false, decoder: "decodeTicketSources"},
  {pattern: /^\/v1\/projects\/[^/]+\/tickets\/[^/]+\/submissions$/, classes: ["tickets"], capability: "ticket_detail_read", cacheable: true, decoder: "decodeSubmissions"},
  {pattern: /^\/v1\/projects\/[^/]+\/tickets\/[^/]+\/submissions\/[^/]+$/, classes: ["tickets"], capability: "ticket_detail_read", cacheable: true, decoder: "decodeSubmissionDetail"},
  {pattern: /^\/v1\/projects\/[^/]+\/messages\/[^/]+$/, classes: ["history"], capability: "ticket_detail_read", cacheable: false, decoder: "decodeNoteDetail"},
  {pattern: /^\/v1\/projects\/[^/]+\/messages\/[^/]+\/deliveries$/, classes: ["history"], capability: "ticket_detail_read", cacheable: false, decoder: "decodeNoteDeliveries"},
];

/** Match one of the eleven ticket read routes; returns null for other routes. */
export function matchTicketRoute(pathname) {
  return ticketRouteSpecs.find(spec => spec.pattern.test(pathname)) ?? null;
}

/** True when `pathname` is a ticket read route that forbids ETag validators (Note, NoteDeliveries, TicketSources). */
export function isUncacheableTicketRoute(pathname) {
  const matched = matchTicketRoute(pathname);
  return matched ? !matched.cacheable : false;
}

/** Describe a read path: its project selector (or null), projection classes and capability. */
export function describe(path) {
  const url = new URL(path, "https://checklist.invalid");
  const ticketMatch = matchTicketRoute(url.pathname);
  const match = ticketMatch ? null : routeTable.find(([pattern]) => pattern.test(url.pathname));
  if (!ticketMatch && !match) return null;
  const project = url.pathname.match(/^\/v1\/projects\/([^/]+)/)?.[1] ?? url.searchParams.get("project_id");
  if (ticketMatch) return {project, classes: ticketMatch.classes, capability: ticketMatch.capability};
  const classes = url.pathname === "/v1/workspace" && url.searchParams.get("text")
    ? ["needs_you", "history", "agents"]
    : /^\/v1\/agents(\/roster)?$/.test(url.pathname) && url.searchParams.get("view") === "work"
      ? ["agents", "tickets", "triages"] : match[1];
  return {project, classes, capability: match[2]};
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
  if ([
    "/v1/web/session", "/v1/events", "/v1/projects", "/v1/workspace/bootstrap",
    "/v1/workspace/activity", "/v1/workspace/overview", "/v1/workspace/overview/summary",
  ].includes(url.pathname)) return false;
  if (/^\/v1\/projects\/[^/]+\/requests\/[^/]+$/.test(url.pathname)) return false;
  if (isUncacheableTicketRoute(url.pathname)) return false;
  return !url.searchParams.has("message_id") && !url.searchParams.has("ids") && describe(path) !== null;
}

export {applySavedNav, defaultFilters, extractNav, isUnfilteredTickets, navToHash, parseNavHash, placeOf} from "./navigation.js";
