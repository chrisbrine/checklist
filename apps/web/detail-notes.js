/* CL-864 T4: Notes detail panel (Notes, Events, All views; browser plain note only; desktop strip handoff).
 * Registers with `detailSegments` for Ticket and Triage Notes tabs. Covers Rows 92, 94, 95, 96, 106. */
import {detailSegments} from "./detail-segments.js";
import {button, el, note} from "./dom.js";
import {Lane, failureText, interrupted} from "./loader.js";
import {noteDetailBehind, renderNoteCard} from "./note-card.js";
import {formatStamp, loadNoteDeliveries, plainText} from "./note-delivery.js";
import {ticketReads} from "./ticket-routes.js";

const notesFilterModes = Object.freeze([
  Object.freeze({id: "notes", label: "Notes", kind: "message"}),
  Object.freeze({id: "events", label: "Events", kind: "event"}),
  Object.freeze({id: "all", label: "All", kind: null}),
]);

/** Filter history rows according to the active Notes / Events / All mode. */
export function filterHistoryRows(rows, mode = "all") {
  const list = Array.isArray(rows) ? rows : [];
  if (mode === "notes") return list.filter(row => row.kind === "message");
  if (mode === "events") return list.filter(row => row.kind !== "message");
  return list;
}

/** Build the `/v1/projects/{p}/history` path for a ticket or Triage with optional `kind=event|message`. */
export function historyRouteFor({project, parentId, parentKind = "ticket", mode = "all", cursor = null, limit = null}) {
  const kind = mode === "notes" ? "message" : mode === "events" ? "event" : null;
  const scope = parentKind === "triage" ? {triageId: parentId, kind, limit} : {taskId: parentId, kind, limit};
  return ticketReads.history(project, scope, cursor);
}

function assertNoteParent(item, parentKind, parentId) {
  if (!parentId) return;
  if (item.parent_id !== parentId || (parentKind && item.parent !== parentKind)) {
    throw new Error("This note does not belong to the open record.");
  }
}

const rowSignature = r => `${r.id}:${r.revision_state ?? ""}:${r.expected_response_state ?? ""}:${r.delivery_state ?? ""}:${r.text_preview ?? ""}`;
const historySignature = rows => rows.map(rowSignature).join("\n");

function collectStaleNotes(state, rows, changed) {
  const byId = new Map(rows.filter(r => r.kind === "message").map(r => [r.id, r])), stale = [];
  for (const [id, detail] of state.details) {
    const row = byId.get(id);
    if (!row) { state.details.delete(id); state.detailStale.delete(id); state.detailErrors.delete(id); state.detailRowSig.delete(id); continue; }
    const sig = rowSignature(row), prev = state.detailRowSig.get(id);
    // Remember the observed row even on failure. detailStale tracks recovery by either read path.
    state.detailRowSig.set(id, sig);
    if (changed || state.detailStale.has(id) || noteDetailBehind(row, detail) || (prev !== undefined && prev !== sig)) {
      state.detailStale.add(id);
      stale.push(id);
    }
  }
  return stale;
}

/** Per-view state for the Notes panel: active filter, loaded full notes, delivery receipts and disclosures. */
export class NotesPanelState {
  mode = "all"; historySig = null;
  details = new Map(); detailLoading = new Set(); detailErrors = new Map(); detailStale = new Set(); detailRowSig = new Map();
  deliveries = new Map(); deliveryOpen = new Set(); revisionsOpen = new Set(); sourcesOpen = new Set();

  reset() {
    this.details.clear(); this.detailLoading.clear(); this.detailErrors.clear(); this.detailStale.clear(); this.detailRowSig.clear();
    this.deliveries.clear(); this.deliveryOpen.clear(); this.revisionsOpen.clear(); this.sourcesOpen.clear();
    this.historySig = null;
  }

  setMode(mode) {
    if (!notesFilterModes.some(item => item.id === mode)) return false;
    this.mode = mode;
    return true;
  }

  /** Fetch one full `NoteDetail` without ETag validators (`no-store`) and verify parent scope when supplied. */
  async loadNoteDetail({reader, project, messageId, parentKind = null, parentId = null, signal}) {
    if (this.detailLoading.has(messageId)) return this.details.get(messageId) ?? null;
    this.detailLoading.add(messageId);
    this.detailErrors.delete(messageId);
    try {
      const reply = await reader.json(ticketReads.note(project, messageId), "decodeNoteDetail",
        {project_id: project, parent_id: messageId}, signal);
      const item = reply?.data?.item ?? reply?.item ?? null;
      if (!item) return null;
      assertNoteParent(item, parentKind, parentId);
      const previous = this.details.get(messageId);
      if (!previous || !noteDetailBehind(previous, item)) this.details.set(messageId, item);
      this.detailStale.delete(messageId);
      return this.details.get(messageId);
    } catch (error) {
      if (!interrupted(error)) this.detailErrors.set(messageId, failureText(error));
      throw error;
    } finally {
      this.detailLoading.delete(messageId);
    }
  }

  /** Reconcile cached full notes with refreshed History rows, reloading stale entries concurrently. */
  async reconcileHistory(rows, opts = {}) {
    const list = Array.isArray(rows) ? rows : [], sig = opts.more ? this.historySig : historySignature(list);
    const stale = collectStaleNotes(this, list, !opts.more && this.historySig !== null && sig !== this.historySig);
    this.historySig = sig;
    if (!opts.reader || !opts.project || !stale.length) return;
    const results = await Promise.allSettled(stale.map(messageId => this.loadNoteDetail({...opts, messageId})));
    for (const res of results) if (res.status === "rejected" && interrupted(res.reason)) throw res.reason;
  }

  /** Fetch one page of `NoteDeliveries` without ETag validators (`no-store`). */
  async loadDeliveries({reader, project, messageId, more = false, signal}) {
    const prev = this.deliveries.get(messageId) ?? {rows: [], next: null, status: "idle", error: null};
    this.deliveries.set(messageId, {...prev, status: "loading", error: null});
    try {
      const data = await loadNoteDeliveries({reader, project, messageId, cursor: more ? prev.next : null, signal});
      const rows = more ? [...prev.rows, ...(data.rows ?? [])] : (data.rows ?? []);
      const state = {rows, next: data.has_more ? data.next_cursor : null, status: "ready", error: null};
      this.deliveries.set(messageId, state);
      return state;
    } catch (error) {
      if (interrupted(error)) return prev;
      const state = {...prev, status: "error", error: error?.message ?? "Could not load delivery receipts."};
      this.deliveries.set(messageId, state);
      return state;
    }
  }
}

function eventLabel(raw) {
  return plainText(raw || "event").replace(/_/g, " ").replace(/^\w/, ch => ch.toUpperCase());
}

/** Render one non-note history event row with zero raw IDs or hashes. */
function renderEventCard(row) {
  const stamp = formatStamp(row.occurred_at);
  return el("li", {className: "event-card", data: {key: `event:${row.id}`}},
    el("div", {className: "event-card-head"},
      el("span", {className: "event-kind small", text: eventLabel(row.event)}),
      row.actor ? el("span", {className: "micro quiet", text: plainText(row.actor)}) : null,
      stamp ? el("time", {className: "micro quiet", text: stamp, attrs: {datetime: row.occurred_at ?? ""}}) : null),
    row.text_preview ? el("p", {className: "event-summary small", text: plainText(row.text_preview)}) : null);
}

function modeSwitcher(activeMode, rows, onMode) {
  const noteCount = rows.filter(r => r.kind === "message").length;
  const eventCount = rows.filter(r => r.kind !== "message").length;
  const counts = {notes: noteCount, events: eventCount, all: rows.length};
  return el("div", {className: "notes-filter-bar", attrs: {role: "group", "aria-label": "History filter"}},
    ...notesFilterModes.map(item => button(
      rows.length ? `${item.label} ${counts[item.id]}` : item.label,
      () => onMode?.(item.id),
      {
        className: "notes-filter-btn",
        attrs: {"aria-pressed": activeMode === item.id ? "true" : "false"},
        data: {key: `notes-mode:${item.id}`},
      },
    )));
}

function composerBlock(ctx) {
  const parentKind = ctx.parentKind ?? "ticket";
  if (ctx.archived) return note("This project is archived. Notes are read-only.", "small quiet");
  if (ctx.host?.available) {
    if (!ctx.host.can("note")) return null;
    const payload = parentKind === "triage"
      ? {project_id: ctx.projectId, triage_id: ctx.parentId}
      : {project_id: ctx.projectId, task_id: ctx.parentId};
    return el("div", {className: "notes-desktop-bar"},
      button(ctx.host.owner?.active ? "Write note or direction…" : "Write note in strip", () => void ctx.host.ask("note", payload).catch(() => {}),
        {className: "notes-strip-trigger", data: {key: "notes:focus-strip"}}));
  }
  if (parentKind === "triage") {
    return note("Notes on a Triage are written in the Checklist desktop app.", "small quiet notes-browser-hint");
  }
  return ctx.composer ? ctx.composer() : null;
}

function emptyMessage(mode, loading) {
  if (loading) return "Loading history…";
  if (mode === "notes") return "No notes yet.";
  if (mode === "events") return "No events recorded.";
  return "No history recorded.";
}

function noteCardState(id, ctx, panelState) {
  const sourceKey = `source:note:${id}`;
  return {
    detail: panelState?.details.get(id) ?? ctx.noteDetails?.get?.(id) ?? null,
    detailLoading: Boolean(panelState?.detailLoading.has(id)),
    detailError: panelState?.detailErrors?.get?.(id) ?? null,
    detailStale: Boolean(panelState?.detailStale?.has?.(id)),
    sourceOpen: Boolean(ctx.openSources?.has?.(sourceKey) || panelState?.sourcesOpen?.has?.(id)),
    deliveryOpen: Boolean(panelState?.deliveryOpen.has(id)),
    deliveryState: panelState?.deliveries.get(id) ?? null,
    revisionsOpen: Boolean(panelState?.revisionsOpen.has(id)),
  };
}

function noteSourceToggle(id, ctx, panelState) {
  if (ctx.onToggleSource) return ctx.onToggleSource;
  return panelState ? (_, next) => { if (next) panelState.sourcesOpen.add(id); else panelState.sourcesOpen.delete(id); } : null;
}

function noteCardContext(row, ctx, panelState) {
  const id = row.id;
  return {
    ...noteCardState(id, ctx, panelState),
    host: ctx.host, handles: ctx.handles ?? null, fileHandles: ctx.fileHandles ?? null,
    onLoadDetail: ctx.onLoadNoteDetail, onToggleSource: noteSourceToggle(id, ctx, panelState),
    onToggleDelivery: ctx.onToggleDelivery, onMoreDeliveries: ctx.onMoreDeliveries, onRefreshDeliveries: ctx.onRefreshDeliveries,
    onToggleRevisions: ctx.onToggleRevisions, onOpenTicket: ctx.onOpenTicket,
    onOpenMedia: ctx.onOpenMedia, onOpenLink: ctx.onOpenLink ?? ctx.onHandOut,
    onCopyUrl: ctx.onCopyUrl, onCopyNoteText: ctx.onCopyNoteText, onHandOut: ctx.onHandOut,
    onCorrect: messageId => ctx.onCorrectNote
      ? ctx.onCorrectNote(messageId)
      : void ctx.host?.ask("note_correct", {project_id: ctx.projectId, message_id: messageId}).catch(() => {}),
    onCopySource: messageId => ctx.onCopyNoteSource
      ? ctx.onCopyNoteSource(messageId)
      : void ctx.host?.ask("copy_text", {project_id: ctx.projectId, message_id: messageId, part: "source"}).catch(() => {}),
  };
}

async function runNoteLoad(pane, laneKey, task, repaint) {
  const view = pane.view;
  if (!["triage", "ticket"].includes(view?.kind)) return;
  const lane = pane.lanes.get(laneKey) ?? new Lane();
  pane.lanes.set(laneKey, lane);
  try {
    const pending = pane.app.run(lane, signal => task(view, signal));
    repaint();
    await pending;
  } catch (error) { if (interrupted(error)) return; }
  if (pane.view === view) repaint();
}

/** Bind `DetailPane` state, actions and lanes into the context expected by `renderNotesPanel`. */
export function bindNotesContext(pane, repaint, notify = null) {
  const loadDel = (messageId, more) => void runNoteLoad(pane, `delivery:${messageId}`, (view, signal) =>
    pane.notesState.loadDeliveries({reader: pane.app.reader, project: view.project, messageId, more, signal}), repaint);
  const project = pane.app.state.projects.find(item => item.id === pane.view?.project);
  const base = pane.actions.notesPanelContext(pane.view.kind);
  return {
    ...base,
    archived: Boolean(project?.archived),
    notesState: pane.notesState,
    composer: () => (pane.app.writes ? base.composer() : null),
    onNotesMode: mode => { if (pane.notesState.setMode(mode)) repaint(); },
    onLoadNoteDetail: row => row?.id && void runNoteLoad(pane, `note:${row.id}`, (view, signal) => pane.notesState.loadNoteDetail({
      reader: pane.app.reader, project: view.project, messageId: row.id, parentKind: view.kind, parentId: view.id, signal,
    }), repaint),
    onToggleDelivery: (messageId, open) => {
      if (open) { pane.notesState.deliveryOpen.add(messageId); if (!pane.notesState.deliveries.has(messageId)) return loadDel(messageId, false); }
      else pane.notesState.deliveryOpen.delete(messageId);
      repaint();
    },
    onMoreDeliveries: messageId => loadDel(messageId, true),
    onRefreshDeliveries: messageId => loadDel(messageId, false),
    onToggleRevisions: (messageId, open) => {
      if (open) pane.notesState.revisionsOpen.add(messageId); else pane.notesState.revisionsOpen.delete(messageId);
      repaint();
    },
    onCopyNoteText: raw => { void globalThis.navigator?.clipboard?.writeText?.(raw)?.catch?.(() => {}); notify?.("Copied source"); },
  };
}

function notesListNode({visible, mode, loading, ctx, panelState}) {
  if (!visible.length) return note(emptyMessage(mode, loading), "hint");
  const label = mode === "events" ? "Events" : "Notes and history";
  const render = row => (row.kind === "message"
    ? renderNoteCard(row, noteCardContext(row, ctx, panelState))
    : renderEventCard(row));
  return el("ul", {className: "notes-list", attrs: {"aria-label": label}}, ...visible.map(render));
}

function notesMoreButton(historyState, ctx) {
  if (!historyState.next || !(ctx.onMoreHistory || ctx.onMore)) return null;
  const load = () => (ctx.onMoreHistory ? ctx.onMoreHistory() : ctx.onMore("history"));
  return button(historyState.status === "loading" ? "Loading…" : "Load more", load,
    {className: "link", data: {key: "more:history"}, attrs: {disabled: historyState.status === "loading"}});
}

/** Render the shared Notes / Events / All panel for a Ticket or Triage detail. */
export function renderNotesPanel(ctx = {}) {
  const historyState = ctx.history ?? ctx.state?.get?.("history") ?? {rows: [], next: null, status: "ready", error: null};
  const panelState = ctx.notesState ?? null;
  const mode = ctx.notesMode ?? panelState?.mode ?? "all";
  const allRows = historyState.rows ?? [];
  const visible = filterHistoryRows(allRows, mode);
  const loading = historyState.status === "loading" && !allRows.length;
  return el("section", {className: "detail-section detail-notes-panel", attrs: {"aria-label": "Notes and history"}},
    modeSwitcher(mode, allRows, ctx.onNotesMode),
    composerBlock(ctx),
    historyState.error ? note(plainText(historyState.error), "warning small") : null,
    notesListNode({visible, mode, loading, ctx, panelState}),
    notesMoreButton(historyState, ctx));
}

detailSegments.register("ticket", "notes", renderNotesPanel);
detailSegments.register("triage", "notes", ctx => renderNotesPanel({...ctx, parentKind: "triage"}));
