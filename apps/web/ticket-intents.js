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
  note: {fields: ["project_id", "task_id", "triage_id"], required: ["project_id"]},
  note_correct: {fields: ["project_id", "message_id"], required: ["project_id", "message_id"]},
  files_add: {fields: ["project_id", "task_id"], required: ["project_id", "task_id"]},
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
  review_form: {fields: ["project_id", "task_id", "form", "request_id", "finding_id"], required: ["project_id", "task_id", "form"], enums: {form: enums.reviewForm}},
  handoff_form: {fields: ["project_id", "task_id", "form"], required: ["project_id", "task_id", "form"], enums: {form: enums.handoffForm}},
  open_request: {fields: ["project_id", "request_id"], required: ["project_id", "request_id"]},
  open_project: {fields: ["project_id"], required: ["project_id"]},
  native_sheet: {fields: ["project_id", "sheet"], required: ["sheet"], enums: {sheet: enums.sheet}},
  native_page: {fields: ["project_id", "page"], enums: {page: enums.nativePage}},
  view: {fields: ["project_id", "query", "open"]},
  saved_view: {fields: ["project_id", "form", "id", "name"], required: ["project_id", "form"], enums: {form: enums.savedViewForm}},
  place: {fields: ["place"], required: ["place"]},
});

function utf8Bytes(value) { return encoder.encode(value).byteLength; }

function serializeAnchor(value) {
  if (!value || typeof value !== "object") throw new TypeError("Invalid anchor");
  const box = {x: Number(value.x), y: Number(value.y), width: Number(value.width ?? 0), height: Number(value.height ?? 0)};
  if (!Object.values(box).every(Number.isFinite)) throw new TypeError("Anchor coordinates must be finite");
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

function checkFieldValue(kind, name, value, spec) {
  if (name === "anchor") return serializeAnchor(value);
  if (name === "query" || name === "open") return serializeJsonField(name, value);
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
      out[name] = checkFieldValue(kind, name, given[name], spec);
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

const cleanTriages = list => (Array.isArray(list) ? list.filter(isIdentifier).slice(0, 200) : []);
const emptyPlaceJson = JSON.stringify({kind: "tickets", openTriages: [], detailWidth: null, segment: null, scrollTop: 0, anchor: null});

/** Read a validated `tickets` place note (max 8,000 bytes). Never stores or restores search text. */
export function readTicketsPlace(text) {
  if (typeof text !== "string" || utf8Bytes(text) > placeMaxBytes) return null;
  let parsed = null;
  try { parsed = JSON.parse(text); } catch { return null; }
  if (!parsed || typeof parsed !== "object" || parsed.kind !== "tickets") return null;
  return {
    kind: "tickets",
    openTriages: cleanTriages(parsed.openTriages),
    detailWidth: boundedInt(parsed.detailWidth, 200, 2000, null),
    segment: detailSegments.has(parsed.segment) ? parsed.segment : null,
    scrollTop: boundedInt(parsed.scrollTop, 0, Infinity, 0),
    anchor: isIdentifier(parsed.anchor) ? parsed.anchor : null,
  };
}

function fitPlaceNote(base, triages) {
  let kept = triages;
  let encoded = JSON.stringify({...base, openTriages: kept});
  while (utf8Bytes(encoded) > placeMaxBytes && kept.length) {
    kept = kept.slice(0, Math.floor(kept.length / 2));
    encoded = JSON.stringify({...base, openTriages: kept});
  }
  return utf8Bytes(encoded) <= placeMaxBytes ? encoded : emptyPlaceJson;
}

/** Serialize a `tickets` place note, dropping search text and trimming open Triages to stay under 8,000 bytes. */
export function writeTicketsPlace({openTriages = [], detailWidth = null, segment = null, scrollTop = 0, anchor = null} = {}) {
  const base = {
    kind: "tickets",
    detailWidth: boundedInt(detailWidth, 200, 2000, null),
    segment: detailSegments.has(segment) ? segment : null,
    scrollTop: boundedInt(scrollTop, 0, Infinity, 0),
    anchor: isIdentifier(anchor) ? anchor : null,
  };
  return fitPlaceNote(base, cleanTriages(openTriages));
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
