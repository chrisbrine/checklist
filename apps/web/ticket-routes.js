/* Shared ticket, Epic, Triage, batch, note and work reads for CL-864 (docs/server/shared-tickets-design.md, "Read contract"). */
import {
  clampText, encodeFilter, isUncacheableTicketRoute, matchTicketRoute, projectPath, query, scopedParts, segment, ticketRouteSpecs,
} from "./routes.js";

export {isUncacheableTicketRoute, matchTicketRoute, ticketRouteSpecs};

/** Address byte budget shared by edge, gateway and server, including `/v1/owner/web` on desktop. */
export const targetBytes = 16_384;
export const ownerWebPrefixBytes = "/v1/owner/web".length;
const maxPageLimit = 50;
const cursorReserveBytes = "&limit=50&cursor=".length + 59;
const encoder = new TextEncoder();

const triageStates = new Set(["current", "past", "all"]);
const stayStates = new Set(["current", "past"]);
const historyKinds = new Set(["event", "message"]);
const tagModes = new Set(["any", "all", "none"]);

/** A filter choice would push the path and query over the edge and server byte limit. */
export class TooManyFilters extends Error {
  constructor() { super("Too many filters for this list. Remove one first."); }
}

/** Measure UTF-8 bytes of a path, optionally including the desktop `/v1/owner/web` prefix and next-page cursor room. */
export function addressBytes(path, {includeOwnerPrefix = true, reserveCursor = false} = {}) {
  return encoder.encode(path).byteLength
    + (includeOwnerPrefix ? ownerWebPrefixBytes : 0)
    + (reserveCursor && !path.includes("cursor=") ? cursorReserveBytes : 0);
}

/** Whether `path` fits within the 16,384-byte address limit. */
export function fitsAddressBudget(path, options = {}) {
  return addressBytes(path, options) <= targetBytes;
}

/** Validate `path` against `targetBytes` before sending; throws `TooManyFilters` when over budget. */
export function checkAddressBudget(path, options = {}) {
  if (!fitsAddressBudget(path, options)) throw new TooManyFilters();
  return path;
}

function limitParam(limit) {
  if (limit === undefined || limit === null || limit === "") return String(maxPageLimit);
  const value = Number(limit);
  if (!Number.isInteger(value) || value < 1 || value > maxPageLimit) {
    throw new RangeError(`Page limit must be between 1 and ${maxPageLimit}`);
  }
  return String(value);
}

function checkedEnum(name, value, allowed) {
  if (value === undefined || value === null || value === "") return null;
  if (!allowed.has(value)) throw new RangeError(`Invalid ${name}: ${value}`);
  return value;
}

function normalizeTagIds(filters) {
  if (!Array.isArray(filters.tag_ids) || !filters.tag_ids.length) return undefined;
  const unique = [...new Set(filters.tag_ids.map(item => scopedParts(item)?.[1] || item).filter(Boolean))];
  if (unique.length > 100) throw new RangeError("At most 100 tag IDs are allowed");
  return unique;
}

/** Encode the closed v1 ticket view with validated trash, multi-tag modes and planned/actual assignees. */
export function encodeTicketFilter(filters = {}) {
  const tagIds = normalizeTagIds(filters);
  const tagMode = checkedEnum("tag_mode", filters.tag_mode, tagModes) ?? undefined;
  return encodeFilter({...filters, ...(tagIds ? {tag_ids: tagIds} : {}), ...(tagMode ? {tag_mode: tagMode} : {})});
}

function ticketListPath(base, filters, cursor, options = null) {
  const qs = query({
    limit: limitParam(options?.limit), cursor, text: clampText(filters?.text ?? ""),
    filter: encodeTicketFilter(filters ?? {}), facets: options?.facets === "none" ? "none" : null,
  });
  return checkAddressBudget(`${base}${qs}`, {includeOwnerPrefix: true, reserveCursor: !cursor});
}

function historyPath(project, {taskId = null, triageId = null, kind = null, limit = null} = {}, cursor = null) {
  if (Boolean(taskId) === Boolean(triageId)) throw new Error("History requires exactly one of taskId or triageId");
  return projectPath(project, `/history${query({
    task_id: taskId, triage_id: triageId, kind: checkedEnum("kind", kind, historyKinds), limit: limitParam(limit), cursor,
  })}`);
}

const ticketSub = (project, ticket, sub, extra = null) =>
  projectPath(project, `/tickets/${segment(ticket)}/${sub}${extra ? query(extra) : ""}`);

/** All changed and new read routes introduced by CL-864 T0 (shared-tickets-design.md#read-contract). */
export const ticketReads = {
  projects: ({archived = false, cursor = null} = {}) =>
    `/v1/projects${query({state: archived ? "archived" : null, cursor})}`,
  allTickets: (filters = {}, cursor = null, options = null) => ticketListPath("/v1/tickets", filters, cursor, options),
  tickets: (project, filters = {}, cursor = null, options = null) =>
    ticketListPath(projectPath(project, "/tickets"), filters, cursor, options),
  projectMore: project => projectPath(project, "?more=1"),
  triages: (project, {triageId = null, state = null, text = "", limit = null} = {}, cursor = null) =>
    projectPath(project, `/triages${query({
      limit: limitParam(limit), cursor, triage_id: triageId, state: checkedEnum("state", state, triageStates), text: clampText(text),
    })}`),
  epics: (project, {epicId = null, text = "", archived = null, limit = null} = {}, cursor = null) =>
    projectPath(project, `/epics${query({
      limit: limitParam(limit), cursor, epic_id: epicId, text: clampText(text),
      archived: typeof archived === "boolean" ? String(archived) : null,
    })}`),
  history: historyPath,
  attachmentsMore: (project, ticket, cursor = null, limit = null) =>
    ticketSub(project, ticket, "attachments", {more: "1", limit: limitParam(limit), cursor}),
  triageStays: (project, triage, {state = null, limit = null} = {}, cursor = null) =>
    projectPath(project, `/triages/${segment(triage)}/stays${query({
      state: checkedEnum("state", state, stayStates), limit: limitParam(limit), cursor,
    })}`),
  triageBatches: (project, triage, cursor = null, limit = null) =>
    projectPath(project, `/triages/${segment(triage)}/batches${query({limit: limitParam(limit), cursor})}`),
  batchDetail: (project, batch, members = null) =>
    projectPath(project, `/batches/${segment(batch)}${query({members})}`),
  ticketRequests: (project, ticket, cursor = null, limit = null) =>
    ticketSub(project, ticket, "requests", {limit: limitParam(limit), cursor}),
  ticketHealth: (project, ticket) => ticketSub(project, ticket, "health"),
  earlierFiles: (project, ticket, cursor = null, limit = null) =>
    ticketSub(project, ticket, "earlier-files", {limit: limitParam(limit), cursor}),
  ticketSources: (project, ticket, cursor = null, limit = null) =>
    ticketSub(project, ticket, "sources", {limit: limitParam(limit), cursor}),
  submissions: (project, ticket, cursor = null, limit = null) =>
    ticketSub(project, ticket, "submissions", {limit: limitParam(limit), cursor}),
  submissionDetail: (project, ticket, submission) =>
    ticketSub(project, ticket, `submissions/${segment(submission)}`),
  note: (project, message) => projectPath(project, `/messages/${segment(message)}`),
  noteDeliveries: (project, message, cursor = null, limit = null) =>
    projectPath(project, `/messages/${segment(message)}/deliveries${query({limit: limitParam(limit), cursor})}`),
};

/** Shared entity-family to live projection class table (kept equal across server, web and Mac surface). */
export const ticketChangeFamilies = Object.freeze({
  task: ["tickets", "triages", "epics", "history"],
  ticket: ["tickets", "triages", "epics", "history"],
  request: ["tickets", "needs_you"],
  human_request: ["tickets", "needs_you"],
  attachment: ["tickets"],
  object: ["tickets"],
  relation: ["tickets"],
  attempt: ["tickets"],
  review: ["tickets"],
  review_request: ["tickets"],
  finding: ["tickets"],
  manifest: ["tickets"],
  batch: ["triages", "tickets"],
  triage: ["tickets", "triages", "epics"],
  group: ["tickets", "triages", "epics"],
  epic: ["tickets", "epics"],
  status: ["tickets", "triages", "taxonomy"],
  tag: ["tickets", "triages", "taxonomy"],
  taxonomy: ["tickets", "triages", "taxonomy"],
  policy: ["policy", "tickets"],
  project: ["projects", "policy", "tickets"],
  project_settings: ["projects", "policy", "tickets"],
  message: ["history"],
  delivery: ["history"],
  session: ["agents", "tickets"],
  import_receipt: ["tickets", "triages", "epics", "history"],
  integration: ["tickets"],
});
