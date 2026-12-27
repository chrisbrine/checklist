/* The four panels of the shared Ticket detail (Ticket, Notes, Files, Work) and Triage detail (Tickets, Notes, Batches, History).
 * Keeps the active panel across ticket switches and window restores, maps single keys 1-4, and exposes a clean registry for T3, T4, T6 and T7. */
import {el} from "./dom.js";

/** Ordered panels for a ticket detail, matching the four panels of the Mac app. */
export const ticketDetailSegments = Object.freeze([
  Object.freeze({id: "ticket", label: "Ticket", key: "1"}),
  Object.freeze({id: "notes", label: "Notes", key: "2"}),
  Object.freeze({id: "files", label: "Files", key: "3"}),
  Object.freeze({id: "work", label: "Work", key: "4"}),
]);

/** Ordered panels for a Triage detail (docs/server/shared-tickets-design.md, "Epics and Triages"). */
export const triageDetailSegments = Object.freeze([
  Object.freeze({id: "tickets", label: "Tickets", key: "1"}),
  Object.freeze({id: "notes", label: "Notes", key: "2"}),
  Object.freeze({id: "batches", label: "Batches", key: "3"}),
  Object.freeze({id: "history", label: "History", key: "4"}),
]);

export function segmentsFor(kind) {
  return kind === "triage" ? triageDetailSegments : ticketDetailSegments;
}

function isEditableTarget(target) {
  const tag = target?.tagName?.toUpperCase?.() ?? "";
  return tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || Boolean(target?.isContentEditable);
}

/** Remembered active segment per detail kind (`ticket` or `triage`), plus 1-4 keyboard resolution. */
export class DetailSegmentState {
  #active = new Map([["ticket", "ticket"], ["triage", "tickets"]]);

  activeFor(kind = "ticket") {
    const list = segmentsFor(kind);
    const current = this.#active.get(kind);
    return list.some(item => item.id === current) ? current : list[0].id;
  }

  select(kind, id) {
    const list = segmentsFor(kind);
    if (!list.some(item => item.id === id)) return false;
    this.#active.set(kind, id);
    return true;
  }

  /** Restore a persisted segment ID when valid for `kind`. */
  restore(kind, id) {
    return typeof id === "string" ? this.select(kind, id) : false;
  }

  /** Map key `"1"`..`"4"` to a segment ID when single-key shortcuts are on and focus is outside text fields. */
  segmentFromKey(kind, event, {singleKeyShortcuts = true} = {}) {
    if (!singleKeyShortcuts || event?.metaKey || event?.ctrlKey || event?.altKey) return null;
    if (isEditableTarget(event?.target)) return null;
    const match = segmentsFor(kind).find(item => item.key === String(event?.key ?? ""));
    return match ? match.id : null;
  }
}

/** Count value when known as a non-negative integer; null when absent (never guessed). */
function knownCount(value) {
  if (value === null || value === undefined || value === "") return null;
  const num = Number(value);
  return Number.isInteger(num) && num >= 0 ? num : null;
}

/** Extract panel badge counts from a ticket detail or section summary without guessing missing values. */
export function ticketSegmentCounts(counts = {}) {
  return {
    ticket: null,
    notes: knownCount(counts.notes),
    files: knownCount(counts.files),
    work: knownCount(counts.work),
  };
}

function moveTab(tabs, index, delta) {
  const next = (index + delta + tabs.length) % tabs.length;
  tabs[next]?.focus();
  return next;
}

/** Render the accessible segment bar (`role="tablist"`) for Ticket or Triage details. */
export function renderDetailSegments({kind = "ticket", active, counts = {}, panelIdPrefix = "detail-panel", onSelect}) {
  const list = segmentsFor(kind);
  const chosen = list.some(item => item.id === active) ? active : list[0].id;
  const buttons = [];
  for (let index = 0; index < list.length; index += 1) {
    const item = list[index];
    const selected = item.id === chosen;
    const count = knownCount(counts[item.id]);
    const labelText = count === null ? item.label : `${item.label} ${count}`;
    const btn = el("button", {
      className: "detail-segment",
      attrs: {
        type: "button",
        role: "tab",
        id: `${panelIdPrefix}-tab-${item.id}`,
        "aria-selected": selected ? "true" : "false",
        "aria-controls": `${panelIdPrefix}-${item.id}`,
        tabindex: selected ? "0" : "-1",
      },
      data: {key: `segment:${kind}:${item.id}`, segment: item.id},
      on: {
        click: () => onSelect?.(item.id),
        keydown: event => {
          const moves = {ArrowRight: 1, ArrowLeft: -1, Home: -index, End: list.length - 1 - index};
          if (!Object.hasOwn(moves, event.key)) return;
          event.preventDefault();
          const next = moveTab(buttons, index, moves[event.key]);
          onSelect?.(list[next].id);
        },
      },
    },
    el("span", {text: item.label}),
    count === null ? null : el("span", {className: "segment-count micro", text: String(count), attrs: {"aria-label": labelText}}));
    buttons.push(btn);
  }
  return el("div", {className: "detail-segments", attrs: {role: "tablist", "aria-label": kind === "triage" ? "Triage sections" : "Ticket sections"}}, ...buttons);
}

/** Panel registry allowing T3 (`ticket`), T4 (`notes`, `files`), T6 (`triage:*`) and T7 (`work`) to mount without touching shared files. */
export class DetailSegmentRegistry {
  #renderers = new Map();

  register(kind, segmentId, renderer) {
    const list = segmentsFor(kind);
    if (!list.some(item => item.id === segmentId)) throw new TypeError(`Unknown segment ${kind}:${segmentId}`);
    if (typeof renderer !== "function") throw new TypeError("Segment renderer must be a function");
    this.#renderers.set(`${kind}:${segmentId}`, renderer);
  }

  get(kind, segmentId) {
    return this.#renderers.get(`${kind}:${segmentId}`) ?? null;
  }

  has(kind, segmentId) {
    return this.#renderers.has(`${kind}:${segmentId}`);
  }
}

export const detailSegments = new DetailSegmentRegistry();
