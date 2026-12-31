/* Ticket relations, prerequisites, canonical duplicate links and live dependency tracking (CL-864 T3).
 * Owns `TicketDependencyTracker` backing `detail.touches(batch)` (docs/server/shared-tickets-design.md, "What makes an answer old"). */
import {stepField} from "./detail-edit.js";
import {button, el, note} from "./dom.js";
import {ticketStateMark} from "./glyphs.js";
import {stripBidi} from "./rich-text.js";
import {projectSelector, scopedKey} from "./routes.js";

const projectWideClasses = new Set(["policy", "projects", "taxonomy", "integration", "integrations", "needs_you"]);
const validInboxStatuses = new Set(["open", "snoozed", "answered"]);

function addId(set, value) {
  if (typeof value === "string" && value) set.add(value);
}

const maxBackHistory = 16;

/** Bounded 16-record Back navigation stack matching macOS `WatchNavigation` (row 24). */
export class BackStack {
  items = [];
  get canBack() { return this.items.length > 0; }
  push(entry) {
    if (!entry) return;
    this.items.push(entry);
    if (this.items.length > maxBackHistory) this.items.shift();
  }
  pop() { return this.items.pop() ?? null; }
  clear() { this.items = []; }
}

function consumeKey(event) { event.preventDefault?.(); event.stopPropagation?.(); event.stopImmediatePropagation?.(); }

function singleKeysEnabled(pane) {
  if (typeof pane.singleKeyShortcuts === "boolean") return pane.singleKeyShortcuts;
  if (typeof pane.app?.main?.singleKeyShortcuts === "boolean") return pane.app.main.singleKeyShortcuts;
  return true;
}

function handleTicketEscape(pane, event) {
  if (pane.flags?.menu) {
    consumeKey(event);
    pane.flags.menu = false;
    pane.repaint?.();
    globalThis.document?.querySelector?.('[data-key="detail:more"]')?.focus?.();
    return;
  }
  if (pane.textInspector.open) { consumeKey(event); pane.textInspector.close(); return; }
  if (pane.app?.inspector?.open) { consumeKey(event); pane.app.inspector.close(); return; }
  if (globalThis.document?.querySelector?.("dialog[open], .pop:popover-open")) return;
  const main = pane.app?.main;
  if (main?.filterPop?.isOpen || main?.viewPop?.isOpen || main?.selection?.active) return;
  consumeKey(event);
  pane.close();
}

/** Keyboard handler for Escape, Back (`Meta+[` / `Alt+ArrowLeft`) and 1-4 segment switching (rows 24, 117). */
export function handleTicketKeydown(pane, event) {
  if (!["ticket", "epic", "triage", "batch"].includes(pane.view?.kind) || event?.defaultPrevented) return;
  if (event.key === "Escape") return void handleTicketEscape(pane, event);
  if ((event.metaKey && event.key === "[") || (event.altKey && event.key === "ArrowLeft")) {
    consumeKey(event);
    return void pane.back();
  }
  if (!["triage", "ticket"].includes(pane.view.kind)) return;
  const seg = pane.segmentState.segmentFromKey(pane.view.kind, event, {singleKeyShortcuts: singleKeysEnabled(pane)});
  if (seg) { consumeKey(event); pane.selectSegment(seg); }
}

/** Pressing an empty part of the list closes details while keeping typed drafts safe (row 117). */
export function handleTicketOutsideClick(pane, event) {
  if (!["ticket", "epic", "triage", "batch"].includes(pane.view?.kind)) return;
  if (!event?.target || event.target.closest?.(".row, button, a, input, select, textarea, details, summary, .toolbar, #detail, dialog")) return;
  pane.close();
}

/** Build the map of normalized https URL -> opaque host handle from a `handles` reply (stringified JSON or object). */
export function indexHostHandles(reply) {
  let data = reply;
  if (typeof reply?.handles === "string") {
    try { data = JSON.parse(reply.handles); } catch { data = null; }
  } else if (reply?.handles && typeof reply.handles === "object") {
    data = reply.handles;
  }
  const map = new Map();
  for (const item of data?.links ?? []) {
    if (typeof item?.url === "string" && typeof item?.handle === "string") map.set(item.url, item.handle);
  }
  return map;
}

const clampBox = (value, min, max) => (Number.isFinite(value) ? Math.min(max, Math.max(min, value)) : 0);

/** Viewport bounding box `{x, y, width, height}` aligned with `ticket-intents.js` and `TicketsSurface.swift`. */
export function anchorRect(node) {
  const rect = node?.getBoundingClientRect?.();
  if (!rect) return null;
  return {
    x: clampBox(rect.left, -10_000, 20_000), y: clampBox(rect.top, -10_000, 20_000),
    width: clampBox(rect.width, 0, 10_000), height: clampBox(rect.height, 0, 10_000),
  };
}

/** Dispatch a desktop quick-panel fact change (`ticket_change`) with a bounded viewport anchor. */
export function dispatchFactChange(pane, what, trigger = null) {
  const summary = pane.data?.summary;
  if (!summary || !pane.host?.can?.("ticket_change")) return;
  const anchor = anchorRect(trigger);
  void pane.host.ask("ticket_change", {
    project_id: summary.project_id, task_id: summary.id, revision: String(summary.revision), what, ...(anchor ? {anchor} : {}),
  }).catch(() => {});
}

function askFormIntent(host, summary, kind, form) {
  if (!host?.can?.(kind)) return;
  const base = {project_id: summary.project_id, task_id: summary.id, form};
  const payload = kind === "review_form" ? base : {...base, revision: String(summary.revision)};
  void host.ask(kind, payload).catch(() => {});
}

function requestTarget(pane, req) {
  const project = req?.project_id || pane.view?.project || pane.data?.summary?.project_id || "";
  const id = req?.id || req?.request_id || "";
  return project && id ? {project, id, status: validInboxStatuses.has(req?.status) ? req.status : "all"} : null;
}

/** Open a specific Needs You request: desktop host intent, or browser Needs You filtered to its project/status and opened. */
export function openRequestInInbox(pane, req) {
  const hit = requestTarget(pane, req);
  if (!hit) return null;
  if (pane.host?.can?.("open_request")) return pane.host.ask("open_request", {project_id: hit.project, request_id: hit.id}).catch(() => {});
  if (pane.app?.state) pane.app.state.inbox = {status: hit.status, project: hit.project, text: ""};
  const view = {kind: "request", project: hit.project, id: hit.id, title: stripBidi(req?.title || "Request"), row: {kind: "request", project_id: hit.project, id: hit.id, ...req}};
  const key = `request:${scopedKey(hit.project, hit.id)}`;
  const open = () => (typeof pane.app?.open === "function" ? pane.app.open(view, {dataset: {key}}) : pane.show?.(view, key));
  const going = pane.app?.go?.({surface: "inbox"});
  if (typeof going?.then === "function") return going.then(() => (pane.app?.state && pane.app.state.surface !== "inbox" ? null : open()));
  return open();
}

/** Dispatch a desktop next-step button action matching `Tests/Shared/next-step.json` and `ticket-intents.js`. */
export function dispatchNextStep(pane, step, trigger = null) {
  const summary = pane.data?.summary;
  if (!summary || !step?.action) return;
  if (step.action === "open_ticket") return void (step.target && pane.openRelated(step.target));
  if (step.action === "open_request") {
    return void (step.target_id && openRequestInInbox(pane, {project_id: summary.project_id, id: step.target_id, status: "open", title: step.button || "Request"}));
  }
  const [kind, detail] = step.action.split(":");
  if (kind === "ticket_change" && detail) return dispatchFactChange(pane, stepField(pane.host, step, detail), trigger);
  askFormIntent(pane.host, summary, kind, detail);
}

/** Tracks the open ticket's own dependency set independently of list rows (for `detail.touches(batch)`). */
export class TicketDependencyTracker {
  projectId = null;
  selector = null;
  taskId = null;
  loaded = false;
  waitsMore = false;
  relationsLoaded = false;
  relationsHasMore = false;
  #detailIds = new Set();
  #relationIds = new Set();

  reset(projectId, taskId) {
    this.projectId = projectId ?? null;
    this.selector = projectId ? projectSelector(projectId) : null;
    this.taskId = taskId ?? null;
    this.loaded = false;
    this.waitsMore = false;
    this.relationsLoaded = false;
    this.relationsHasMore = false;
    this.#detailIds = new Set();
    this.#relationIds = new Set();
  }

  clear() { this.reset(null, null); }

  updateDetail(detail) {
    this.loaded = Boolean(detail);
    this.waitsMore = Boolean(detail?.summary?.waits_more);
    this.#detailIds = new Set();
    addId(this.#detailIds, this.taskId);
    for (const id of detail?.summary?.waits_ids ?? []) addId(this.#detailIds, id);
    addId(this.#detailIds, detail?.summary?.waits_for?.id);
    addId(this.#detailIds, detail?.step?.waits_for?.id);
    addId(this.#detailIds, detail?.step?.canonical?.id);
  }

  markRelationsIncomplete() { this.relationsLoaded = false; }

  updateRelations(rows = [], hasMore = false) {
    this.relationsLoaded = true;
    this.relationsHasMore = Boolean(hasMore);
    this.#relationIds = new Set();
    for (const row of rows) {
      addId(this.#relationIds, row?.other?.id);
      addId(this.#relationIds, row?.source_id);
      addId(this.#relationIds, row?.target_id);
    }
  }

  dependencyIds() {
    const out = new Set([this.taskId, ...this.#detailIds, ...this.#relationIds].filter(Boolean));
    return out;
  }

  #isIncomplete() {
    return !this.loaded || this.waitsMore || !this.relationsLoaded || this.relationsHasMore;
  }

  #matchesDeltas(batch) {
    if (this.#isIncomplete() || batch.ticketScopeComplete?.get(this.selector) !== true) return true;
    const deltas = batch.tickets?.get(this.selector);
    if (!deltas?.size) return true;
    for (const id of this.dependencyIds()) if (deltas.has(id)) return true;
    return false;
  }

  /** True when a coalesced live SSE batch affects the open ticket, any prerequisite, link or project rule. */
  touches(batch) {
    if (!this.projectId || !this.taskId || !batch) return false;
    if (batch.all) return true;
    const classes = batch.changes?.get(this.selector);
    if (!classes?.size) return false;
    for (const cls of classes) if (projectWideClasses.has(cls)) return true;
    return (classes.has("tickets") || classes.has("history")) && this.#matchesDeltas(batch);
  }
}

const categoryToState = {active: "active", review: "review", ready: "ready", queued: "queued", blocked: "blocked", parked: "parked", draft: "draft", done: "done", completed: "done", canceled: "canceled", cancelled: "canceled"};

function relationLabel(row, taskId) {
  const outgoing = row.source_id === taskId;
  if (row.relation === "duplicate_of") return outgoing ? "Duplicate of" : "Duplicated by";
  if (row.relation === "depends_on") {
    if (row.required === false) return outgoing ? "Order after" : "Order before";
    return outgoing ? "Waits for" : "Blocks";
  }
  if (row.relation === "blocks") return outgoing ? "Blocks" : "Waits for";
  return "Related";
}

function linkTargetRow({role, target, keyText, titleText, state, statusName, satisfied, reason, onOpen}) {
  const stateKey = categoryToState[state] ?? "queued";
  const openBtn = target && onOpen
    ? button(`${keyText}${titleText ? ` · ${titleText}` : ""}`, () => onOpen(target), {
      className: "link detail-link-target", data: {key: `link:${target.project_id}:${target.id}`},
    })
    : el("span", {className: "detail-link-plain", text: `${keyText}${titleText ? ` · ${titleText}` : ""}`});
  return el("li", {className: "detail-link-row"},
    el("span", {className: "detail-link-role micro quiet", text: role}),
    statusName ? ticketStateMark(stateKey, stripBidi(statusName)) : null,
    openBtn,
    satisfied === true ? el("span", {className: "micro accept", text: "Satisfied"}) : null,
    reason ? el("p", {className: "detail-link-reason small quiet", text: stripBidi(reason)}) : null);
}

function refLinkRow(role, ref, onOpenTicket, extra = {}) {
  return linkTargetRow({
    role, target: ref, keyText: stripBidi(ref.key), titleText: stripBidi(ref.title),
    state: ref.status_category, statusName: ref.status_name, satisfied: extra.satisfied ?? null, reason: extra.reason ?? null, onOpen: onOpenTicket,
  });
}

function relationLinkRow(row, taskId, seenKeys, onOpenTicket) {
  const other = row.other, keyText = stripBidi(other?.key ?? row.target_key ?? "");
  const fallbackTarget = row.target_id && row.target_id !== taskId ? {id: row.target_id, project_id: row.project_id, key: keyText, title: keyText} : null;
  const target = other ?? fallbackTarget;
  if (target) seenKeys.add(target.id);
  return linkTargetRow({
    role: relationLabel(row, taskId), target, keyText, titleText: stripBidi(other?.title ?? ""),
    state: other?.status_category ?? row.state, statusName: other?.status_name ?? null,
    satisfied: row.satisfied ?? null, reason: row.reason ?? null, onOpen: onOpenTicket,
  });
}

function collectLinkItems(detail, relations, taskId, onOpenTicket) {
  const items = [], seenKeys = new Set();
  const canonical = detail?.step?.canonical;
  if (canonical) {
    seenKeys.add(`canonical:${canonical.id}`);
    items.push(refLinkRow("Duplicate of", canonical, onOpenTicket));
  }
  for (const row of relations?.rows ?? []) items.push(relationLinkRow(row, taskId, seenKeys, onOpenTicket));
  const waits = detail?.step?.waits_for ?? detail?.summary?.waits_for;
  if (waits && !seenKeys.has(waits.id)) items.push(refLinkRow("Waits for", waits, onOpenTicket, {satisfied: false}));
  return items;
}

function triageLinkRow(summary, facetName) {
  const triageName = summary.triage_id ? facetName?.("triages", summary.triage_id) : null;
  if (!triageName || triageName === summary.triage_id) return null;
  return el("li", {className: "detail-link-row"},
    el("span", {className: "detail-link-role micro quiet", text: "Part of"}),
    el("span", {className: "detail-link-plain", text: stripBidi(triageName)}));
}

function linksMoreButton(relations, loading, onMoreRelations) {
  if (!relations?.next || !onMoreRelations) return null;
  return button(loading ? "Loading…" : "Load more links", onMoreRelations, {className: "link", data: {key: "more:relations"}});
}

/** Render ticket links (canonical duplicate, prerequisites, relations and Triage membership). Never shows raw IDs/revisions. */
export function renderDetailLinks({detail, relations = null, facetName = null, onOpenTicket = null, onMoreRelations = null}) {
  const summary = detail?.summary;
  if (!summary) return null;
  const items = collectLinkItems(detail, relations, summary.id, onOpenTicket);
  const triage = triageLinkRow(summary, facetName);
  if (triage) items.push(triage);
  const loading = relations?.status === "loading";
  if (!items.length && !relations?.error && !loading) return null;
  return el("section", {className: "detail-section detail-links", attrs: {"aria-label": "Links"}},
    el("h3", {text: "Links"}),
    relations?.error ? note(relations.error, "warning small") : null,
    items.length ? el("ul", {className: "detail-links-list"}, ...items) : note("Loading links…", "small quiet"),
    linksMoreButton(relations, loading, onMoreRelations));
}
