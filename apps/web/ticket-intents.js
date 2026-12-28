/* What the shared Tickets and Epics pages may ask of a desktop app (docs/server/shared-tickets-design.md, "What the page may ask").
 * Every intent carries only displayed IDs, revisions, opaque handles or window-local view state.
 * No kind signs, sends, retries, writes to the pasteboard or launches another app; opening a native panel or sheet changes nothing. */
import {offerPage} from "./media-host.js";
import {isIdentifier} from "./routes.js";

const contract = 1;
export const fieldMaxBytes = 8_192;
export const bulkTaskIdsMaxBytes = 131_072;
export const bulkMaxTickets = 200;
export const placeMaxBytes = 8_000;
const encoder = new TextEncoder();
const detailSegments = new Set(["ticket", "notes", "files", "work", "tickets", "batches", "history"]);
const openedKinds = new Set(["ticket", "triage", "batch", "epic", "project"]);
const anchorPrefixes = ["ticket:", "triage:", "epic:"];
const handleShape = /^[0-9a-fA-F-]{16,128}$/;

const enums = {
  what: new Set(["status", "priority", "tags", "assignee", "epic"]),
  ticketForm: new Set(["title", "brief", "acceptance", "links", "archive"]),
  copyPart: new Set(["source", "id"]),
  group: new Set(["epic", "triage"]),
  groupForm: new Set(["new", "edit", "archive", "members", "move_in", "move_out", "status", "orchestrate", "finish"]),
  bulkChange: new Set(["status", "tags", "assignee", "epic", "triage", "archive", "undo", "recover"]),
  workForm: new Set(["start", "checkpoint", "submit", "decision", "release", "acknowledge", "recover_claim", "check_stopped", "complete"]),
  reviewForm: new Set(["prepare", "retry", "inspect", "waive", "release"]),
  handoffForm: new Set(["codex", "manual", "access"]),
  sheet: new Set(["project_settings", "requirements"]),
  savedViewForm: new Set(["list", "apply", "save", "update", "remove", "defaults"]),
  nativePage: new Set(["tickets", "epics"]),
};

/** Closed table of every intent kind the Tickets/Epics surface may send to the desktop host. */
export const ticketIntentKinds = Object.freeze({
  ticket_selection: {fields: ["project_id", "task_id", "triage_id", "revision"], oneOf: [["task_id", "triage_id"]], required: ["project_id", "revision"]},
  deselect: {fields: ["project_id"]},
  ticket_change: {fields: ["project_id", "task_id", "revision", "what", "anchor"], required: ["project_id", "task_id", "revision", "what"], enums: {what: enums.what}},
  ticket_form: {fields: ["project_id", "task_id", "revision", "form"], required: ["project_id", "task_id", "revision", "form"], enums: {form: enums.ticketForm}},
  new_ticket: {fields: ["project_id", "epic_id"], required: ["project_id"]},
  note: {fields: ["project_id", "task_id", "triage_id"], oneOf: [["task_id", "triage_id"]], required: ["project_id"]},
  note_correct: {fields: ["project_id", "message_id"], required: ["project_id", "message_id"]},
  files_add: {fields: ["project_id", "task_id", "revision"], required: ["project_id", "task_id", "revision"]},
  file_manage: {fields: ["project_id", "task_id", "handle"], required: ["project_id", "task_id", "handle"]},
  file_lookup: {fields: ["project_id", "task_id"], required: ["project_id", "task_id"]},
  source_lookup: {fields: ["project_id", "task_id"], required: ["project_id", "task_id"]},
  handles: {fields: ["project_id", "task_id", "message_id"], oneOf: [["task_id", "message_id"]], required: ["project_id"]},
  hand_out: {fields: ["project_id", "handle"], required: ["project_id", "handle"]},
  row_menu: {fields: ["project_id", "task_id", "anchor"], required: ["project_id", "task_id"]},
  copy_text: {fields: ["project_id", "task_id", "message_id", "part"], oneOf: [["task_id", "message_id"]], required: ["project_id", "part"], enums: {part: enums.copyPart}},
  group_form: {fields: ["project_id", "group", "group_id", "revision", "form"], required: ["project_id", "group", "form"], enums: {group: enums.group, form: enums.groupForm}},
  bulk_form: {fields: ["project_id", "task_ids", "change"], required: ["project_id", "change"], enums: {change: enums.bulkChange}},
  work_form: {fields: ["project_id", "task_id", "revision", "form"], required: ["project_id", "task_id", "revision", "form"], enums: {form: enums.workForm}},
  review_form: {fields: ["project_id", "task_id", "form", "target_id", "request_id", "finding_id"], atMostOne: [["target_id", "request_id", "finding_id"]], required: ["project_id", "task_id", "form"], enums: {form: enums.reviewForm}},
  handoff_form: {fields: ["project_id", "task_id", "form"], required: ["project_id", "task_id", "form"], enums: {form: enums.handoffForm}},
  open_request: {fields: ["project_id", "request_id"], required: ["project_id", "request_id"]},
  open_project: {fields: ["project_id"], required: ["project_id"]},
  native_sheet: {fields: ["project_id", "sheet"], required: ["project_id", "sheet"], enums: {sheet: enums.sheet}},
  native_page: {fields: ["project_id", "page"], enums: {page: enums.nativePage}},
  view: {fields: ["project_id", "query", "open"]},
  saved_view: {fields: ["project_id", "form", "id", "name"], required: ["form"], enums: {form: enums.savedViewForm}},
  place: {fields: ["place"], required: ["place"]},
});

function utf8Bytes(value) { return encoder.encode(value).byteLength; }

const inRange = (value, min, max) => Number.isFinite(value) && value >= min && value <= max;

function serializeAnchor(value) {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new TypeError("Invalid anchor");
  const box = {x: Number(value.x), y: Number(value.y), width: Number(value.width ?? 0), height: Number(value.height ?? 0)};
  if (!inRange(box.x, -10_000, 20_000) || !inRange(box.y, -10_000, 20_000)) throw new RangeError("Anchor coordinates out of bounds");
  if (!inRange(box.width, 0, 10_000) || !inRange(box.height, 0, 10_000)) throw new RangeError("Anchor dimensions out of bounds");
  return JSON.stringify(box);
}

function serializeBulkIds(ids, change) {
  const withoutSelection = change === "undo" || change === "recover";
  if (ids === undefined || ids === null) {
    if (withoutSelection) return null;
    throw new TypeError("bulk_form requires task_ids");
  }
  if (!Array.isArray(ids) || !ids.length || ids.length > bulkMaxTickets) throw new RangeError("bulk_form requires 1 to 200 task_ids");
  const clean = ids.map(String);
  if (!clean.every(isIdentifier) || new Set(clean).size !== clean.length) throw new TypeError("Invalid bulk task_id");
  const encoded = JSON.stringify(clean);
  if (utf8Bytes(encoded) > bulkTaskIdsMaxBytes) throw new RangeError("task_ids exceeds 131,072 bytes");
  return encoded;
}

function normalizeOpenedRecord(entry, fallbackProject) {
  if (!entry || typeof entry !== "object" || Array.isArray(entry)) throw new TypeError("Invalid opened record");
  const project = entry.project ?? fallbackProject ?? "";
  if (!openedKinds.has(entry.kind) || !isIdentifier(project) || !isIdentifier(entry.id)) throw new TypeError("Invalid opened record");
  return {id: entry.id, kind: entry.kind, project};
}

function serializeOpened(value, fallbackProject) {
  const parsed = typeof value === "string" ? JSON.parse(value) : value;
  const list = Array.isArray(parsed) ? parsed : [parsed];
  if (list.length > 16) throw new RangeError("At most 16 opened records allowed");
  const serialized = JSON.stringify(list.map(entry => normalizeOpenedRecord(entry, fallbackProject)));
  if (utf8Bytes(serialized) > fieldMaxBytes) throw new RangeError(`open exceeds ${fieldMaxBytes} bytes`);
  return serialized;
}

function serializeJsonField(name, value) {
  const serialized = typeof value === "string" ? value : JSON.stringify(value);
  if (utf8Bytes(serialized) > fieldMaxBytes) throw new RangeError(`${name} exceeds ${fieldMaxBytes} bytes`);
  return serialized;
}

function checkTextField(kind, name, value, spec) {
  const text = String(value);
  const limit = kind === "place" && name === "place" ? placeMaxBytes : fieldMaxBytes;
  if (utf8Bytes(text) > limit) throw new RangeError(`${name} exceeds ${limit} bytes`);
  if (name === "handle" && !handleShape.test(text)) throw new TypeError("Invalid opaque handle");
  if (spec.enums?.[name] && !spec.enums[name].has(text)) throw new TypeError(`Invalid ${name} for ${kind}`);
  return text;
}

function checkFieldValue(kind, name, value, spec, given) {
  if (name === "anchor") return serializeAnchor(value);
  if (name === "open") return serializeOpened(value, given.project_id);
  if (name === "query") return serializeJsonField(name, value);
  return checkTextField(kind, name, value, spec);
}

const isPresent = value => value !== undefined && value !== null && value !== "";

function assertIntentShape(kind, given, spec) {
  const allowed = new Set(spec.fields);
  const extra = Object.keys(given).find(key => given[key] !== undefined && !allowed.has(key));
  if (extra) throw new TypeError(`Unknown field ${extra} for ${kind}`);
  const missing = (spec.required ?? []).find(req => !isPresent(given[req]));
  if (missing) throw new TypeError(`Missing ${missing} for ${kind}`);
  for (const pair of spec.oneOf ?? []) {
    if (pair.filter(key => isPresent(given[key])).length !== 1) throw new TypeError(`${kind} requires exactly one of ${pair.join(", ")}`);
  }
  for (const group of spec.atMostOne ?? []) {
    if (group.filter(key => isPresent(given[key])).length > 1) throw new TypeError(`${kind} accepts at most one of ${group.join(", ")}`);
  }
}

/** Validate and normalize one host intent against the closed contract; refuses unknown kinds, extra fields and oversized values. */
export function buildTicketIntent(kind, given = {}) {
  if (!Object.hasOwn(ticketIntentKinds, kind)) throw new TypeError(`Unknown ticket intent: ${kind}`);
  if (!given || typeof given !== "object" || Array.isArray(given)) throw new TypeError("Intent payload must be an object");
  const spec = ticketIntentKinds[kind];
  assertIntentShape(kind, given, spec);
  const out = {};
  for (const name of spec.fields) {
    if (kind === "bulk_form" && name === "task_ids") {
      const encoded = serializeBulkIds(given.task_ids, given.change);
      if (encoded !== null) out.task_ids = encoded;
    } else if (given[name] !== undefined && given[name] !== null) {
      out[name] = checkFieldValue(kind, name, given[name], spec, given);
    }
  }
  return out;
}

/** Build a row-menu intent for a displayed row, or the browser fallback menu items (Row 62). */
export function rowMenuAction(host, {projectId, taskId, anchor = null}) {
  if (host?.can("row_menu")) return {mode: "host", ask: () => host.ask("row_menu", {project_id: projectId, task_id: taskId, ...(anchor ? {anchor} : {})})};
  return {mode: "browser", items: Object.freeze([{id: "open", label: "Open"}, {id: "copy_key", label: "Copy key"}])};
}

function boundedInt(value, min, max, fallback) {
  return Number.isFinite(value) && value >= min && value <= max ? Math.round(value) : fallback;
}

function cleanTriages(list, fallbackProject) {
  if (!Array.isArray(list)) return [];
  const out = [];
  for (const item of list) {
    if (out.length >= 64) break;
    if (typeof item === "string" && isIdentifier(item) && isIdentifier(fallbackProject)) {
      out.push({id: item, project: fallbackProject});
    } else if (item && typeof item === "object" && isIdentifier(item.project) && isIdentifier(item.id)) {
      out.push({id: item.id, project: item.project});
    }
  }
  return out;
}

function canonicalAnchorItem(item) {
  if (typeof item !== "string") return null;
  const prefix = anchorPrefixes.find(p => item.startsWith(p));
  if (!prefix) return null;
  try {
    const pair = JSON.parse(item.slice(prefix.length));
    if (!Array.isArray(pair) || pair.length !== 2 || !isIdentifier(pair[0]) || !isIdentifier(pair[1])) return null;
    const canonical = prefix + JSON.stringify(pair);
    return canonical === item ? canonical : null;
  } catch { return null; }
}

function cleanAnchors(list) {
  if (!Array.isArray(list)) return [];
  const out = [];
  for (const row of list) {
    if (out.length >= 3 || !row || typeof row !== "object") continue;
    const item = canonicalAnchorItem(row.item);
    const top = boundedInt(row.top, -100_000, 100_000, null);
    if (item && top !== null) out.push({item, top});
  }
  return out;
}

function cleanOpen(value, fallbackProject) {
  if (!value || typeof value !== "object" || Array.isArray(value)) return null;
  const project = value.project ?? fallbackProject ?? "";
  return openedKinds.has(value.kind) && isIdentifier(project) && isIdentifier(value.id)
    ? {id: value.id, kind: value.kind, project}
    : null;
}

function cleanPlaceObject(raw) {
  const project = isIdentifier(raw.project) ? raw.project : "";
  const paneWidth = boundedInt(raw.paneWidth ?? raw.detailWidth, 240, 1_200, null);
  const segment = detailSegments.has(raw.segment) ? raw.segment : null;
  const open = cleanOpen(raw.open, project);
  const note = {anchors: cleanAnchors(raw.anchors), kind: "tickets"};
  if (open) note.open = open;
  note.openTriages = cleanTriages(raw.openTriages, project);
  if (paneWidth !== null) note.paneWidth = paneWidth;
  note.project = project;
  note.scrollTop = boundedInt(raw.scrollTop, 0, 1_000_000, 0);
  if (segment) note.segment = segment;
  note.tab = raw.tab === "epics" ? "epics" : "tickets";
  return note;
}

const emptyPlaceJson = JSON.stringify({anchors: [], kind: "tickets", openTriages: [], project: "", scrollTop: 0, tab: "tickets"});

/** Read a validated `tickets` place note (max 8,000 bytes). Never stores or restores search text. */
export function readTicketsPlace(text) {
  if (typeof text !== "string" || utf8Bytes(text) > placeMaxBytes) return null;
  let parsed = null;
  try { parsed = JSON.parse(text); } catch { return null; }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed) || parsed.kind !== "tickets") return null;
  return cleanPlaceObject(parsed);
}

/** Serialize a `tickets` place note, dropping search text and trimming open Triages to stay under 8,000 bytes. */
export function writeTicketsPlace(input = {}) {
  const note = cleanPlaceObject(input ?? {});
  let triages = note.openTriages;
  let encoded = JSON.stringify({...note, openTriages: triages});
  while (utf8Bytes(encoded) > placeMaxBytes && triages.length) {
    triages = triages.slice(0, Math.floor(triages.length / 2));
    encoded = JSON.stringify({...note, openTriages: triages});
  }
  return utf8Bytes(encoded) <= placeMaxBytes ? encoded : emptyPlaceJson;
}

function resolvePort(scope) {
  const candidate = scope?.__checklistHost ?? null;
  return candidate?.version === contract && typeof candidate.request === "function" ? candidate : null;
}

/** Capability-gated adapter around `window.__checklistHost` for the shared Tickets and Epics pages. */
export class TicketHost {
  #port;
  #grants;

  constructor(scope = globalThis.window) {
    this.#port = resolvePort(scope);
    this.#grants = new Set(Array.isArray(this.#port?.capabilities) ? this.#port.capabilities : []);
    this.modifier = this.#port?.modifier === "Ctrl" ? "Ctrl " : "⌘";
  }

  get available() { return this.#port !== null; }
  get hasStrip() { return this.can("ticket_selection"); }
  get place() { return this.can("place") ? readTicketsPlace(this.#port.place) : null; }
  can(capability) { return this.#grants.has(capability); }

  deselect(view) {
    if (["ticket", "triage"].includes(view?.kind) && this.can("deselect")) {
      void this.ask("deselect", {project_id: view.project}).catch(() => {});
    }
  }

  selectTicket(view, revision) {
    if (this.hasStrip) void this.ask("ticket_selection", {project_id: view.project, task_id: view.id, revision}).catch(() => {});
  }

  /** Send a closed, validated intent to the desktop host. Rejects if unsupported or malformed. */
  ask(kind, given = {}) {
    let payload;
    try { payload = buildTicketIntent(kind, given); } catch (error) { return Promise.reject(error); }
    if (!this.can(kind)) return Promise.reject(new Error(`The Checklist app does not offer ${kind}`));
    try { return Promise.resolve(this.#port.request(kind, payload)); } catch (error) { return Promise.reject(error); }
  }

  /** Offer the read-only navigation commands that the desktop host may call on the page. */
  offer({refresh, move, select, find, back, close, preview}, scope = globalThis.window) {
    if (!this.#port) return;
    offerPage(scope, {refresh, move, select});
    const {setTextScale, version} = scope.__checklistPage;
    scope.__checklistPage = Object.freeze({version, refresh, move, select, find, back, close, preview, setTextScale});
  }
}
