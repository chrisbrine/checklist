/* Shared ticket row renderer and in-place DOM patcher (CL-864 T2: rows 52, 53, 61, 62).
 * Keeps row DOM elements stable across live updates, never prints raw IDs/hashes/revisions,
 * strips direction marks, and keeps non-overlapping hit targets with an accessible row menu. */
import {el} from "./dom.js";
import {glyph, ticketStateMark, ticketStates} from "./glyphs.js";
import {hideSourceTags, sourceBadge} from "./integrations-filter.js";
import {Popover, menuRow} from "./popover.js";
import {scopedKey} from "./routes.js";
import {displayCategory, facetOf} from "./ticket-groups.js";
import {rowMenuAction} from "./ticket-intents.js";
import {stripBidi} from "./web-helpers.js";

export {stripBidi};
const monthNames = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const fullMonths = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

const activeText = value => stripBidi(typeof value === "string" ? value.trim() : "");

/** Active attempt wait and concise progress (sent by the server only while an attempt holds the ticket). */
export function activeAttempt(ticket) {
  const progress = activeText(ticket?.active_progress);
  return {
    wait: activeText(ticket?.waiting_for_resource),
    progress: progress && ticket?.active_progress_truncated ? `${progress}…` : progress,
  };
}

/** Compact relative age ("20m", "3h", "3d", "12 Dec") for row display. */
export function formatAge(iso, nowMs = Date.now()) {
  if (!iso) return "";
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return "";
  const minutes = Math.max(0, Math.floor((nowMs - ms) / 60_000));
  if (minutes < 1) return "now";
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours}h`;
  const days = Math.floor(hours / 24);
  if (days < 14) return `${days}d`;
  if (days < 60) return `${Math.floor(days / 7)}w`;
  const date = new Date(ms);
  return `${date.getUTCDate()} ${monthNames[date.getUTCMonth()]}`;
}

/** Full human-readable date for screen readers (never only in a tooltip). */
export function formatFullDate(iso) {
  if (!iso) return "";
  const ms = Date.parse(iso);
  if (!Number.isFinite(ms)) return "";
  const date = new Date(ms);
  return `${date.getUTCDate()} ${fullMonths[date.getUTCMonth()]} ${date.getUTCFullYear()}`;
}

function ticketTimestamp(ticket) {
  return (ticket.triage_id ? ticket.entered_at : null) || ticket.created_at || ticket.updated_at || null;
}

/** Build ordered second-line parts: needs you, blocked by, status reason, wait, progress. */
export function secondLineParts(ticket) {
  const parts = [];
  const reqCount = Number(ticket.request_count ?? 0);
  if (reqCount > 0) parts.push({kind: "needs", text: reqCount === 1 ? "Needs you" : `${reqCount} questions wait for you`});
  if (ticket.waits_for?.key) {
    const total = Number(ticket.waits_count ?? 1);
    const extra = total > 1 ? ` and ${total - 1} more` : "";
    parts.push({kind: "blocked", text: `Waits for ${stripBidi(ticket.waits_for.key)}${extra}`});
  }
  const reason = activeText(ticket.status_reason);
  if (reason) parts.push({kind: "reason", text: reason});
  const {wait, progress} = activeAttempt(ticket);
  if (wait) parts.push({kind: "wait", text: `Waiting: ${wait}`});
  if (progress) parts.push({kind: "progress", text: progress});
  return parts;
}

const hasText = value => typeof value === "string" && value.length > 0 && activeText(value).length > 0;

/** Zero-allocation check for whether `ticket` displays a second line (used in virtual-scroll height math). */
export function hasSecondLine(ticket) {
  return Boolean(ticket) && (Number(ticket.request_count ?? 0) > 0 || Boolean(ticket.waits_for?.key)
    || hasText(ticket.status_reason) || hasText(ticket.waiting_for_resource) || hasText(ticket.active_progress));
}

function prioritySpec(priority) {
  if (priority === "urgent") return {word: "Urgent", cls: "row-prio urgent"};
  if (priority === "high") return {word: "High", cls: "row-prio high"};
  return null;
}

function assigneeInfo(ticket, ownerName = null) {
  const actual = activeText(ticket.actual_assignee);
  if (actual) {
    const label = ownerName && actual === ownerName ? "You" : actual;
    return {label, planned: false, spoken: `Assigned to ${label}`};
  }
  const planned = activeText(ticket.planned_assignee);
  if (planned) {
    const label = ownerName && planned === ownerName ? "You" : planned;
    return {label, planned: true, spoken: `Planned for ${label}`};
  }
  return null;
}

function rowFieldsOf(ctx) {
  if (ctx.rowFields) return ctx.rowFields;
  return {project: Boolean(ctx.showProject), epic: !ctx.shared, tags: false, source: true};
}

function renderSecondLine(parts, isDesktop) {
  if (!parts.length) return null;
  const nodes = [];
  for (let i = 0; i < parts.length; i += 1) {
    if (i > 0) nodes.push(el("span", {className: "sub-sep", text: " · ", attrs: {"aria-hidden": "true"}}));
    const part = parts[i];
    if (part.kind === "wait") {
      nodes.push(el("span", {className: "sub-wait", text: part.text, data: {tone: "waiting"}}));
    } else if (part.kind === "progress") {
      nodes.push(el("span", {className: "progress", attrs: isDesktop ? {} : {title: part.text}},
        el("span", {className: "visually-hidden", text: "Progress: "}), el("span", {text: part.text})));
    } else {
      nodes.push(el("span", {className: `sub-${part.kind}`, text: part.text}));
    }
  }
  return el("span", {className: "row-sub"}, ...nodes);
}

function metaTextParts(ticket, ctx, fields, hasSource) {
  const parts = [];
  if (fields.project) parts.push(stripBidi(ctx.projectName?.(ticket.project_id) ?? ""));
  const epic = fields.epic ? facetOf(ctx.facets?.epics ?? [], ticket.project_id, ticket.epic_id) : null;
  if (epic) parts.push(`Epic: ${stripBidi(epic.name)}`);
  if (fields.tags) {
    const joined = hideSourceTags(ticket.tags, hasSource).map(t => stripBidi(t.name)).filter(Boolean).join(", ");
    if (joined) parts.push(`Tags: ${joined}`);
  }
  return parts.filter(Boolean);
}

function renderMeta(ticket, ctx, fields) {
  const source = fields.source !== false ? sourceBadge(ticket.source) : null;
  const textParts = metaTextParts(ticket, ctx, fields, Boolean(source));
  if (!textParts.length && !source) return null;
  const nodes = [];
  if (textParts.length) nodes.push(el("span", {className: "meta-prefix", text: textParts.join(" · ")}));
  if (textParts.length && source) nodes.push(el("span", {className: "meta-sep", text: " · ", attrs: {"aria-hidden": "true"}}));
  if (source) nodes.push(source);
  return el("span", {className: source ? "meta has-source" : "meta"}, ...nodes);
}

function bugSign() {
  return el("span", {className: "row-bug"},
    el("span", {className: "bug-dot", attrs: {"aria-hidden": "true"}}),
    el("span", {className: "visually-hidden", text: "Bug"}));
}

function stateNode(ticket, ctx) {
  const category = displayCategory(ticket);
  const spec = ticketStates[category] ?? ticketStates.queued;
  const name = stripBidi(ticket.status_name) || spec.word;
  const sectionMatches = ctx.group === "status" && name.toLowerCase() === spec.word.toLowerCase();
  const mark = ticketStateMark(category, name);
  mark.classList.toggle("row-state", true);
  if (sectionMatches && !ticket.archived) mark.classList.toggle("sign-only", true);
  if (ticket.archived) mark.append(el("span", {className: "row-archived-note micro", text: "Archived"}));
  return {mark, word: ticket.archived ? `${name}, archived` : name};
}

function buildRowParts(ticket, ctx) {
  const fields = rowFieldsOf(ctx);
  const {mark, word: stateWord} = stateNode(ticket, ctx);
  const prio = prioritySpec(ticket.priority);
  const who = assigneeInfo(ticket, ctx.ownerName);
  const ts = ticketTimestamp(ticket);
  const age = formatAge(ts, ctx.nowMs);
  const fullDate = formatFullDate(ts);
  const subParts = secondLineParts(ticket);
  const meta = renderMeta(ticket, ctx, fields);
  const facts = [
    prio ? el("span", {className: prio.cls}, el("span", {text: `↑ ${prio.word}`})) : null,
    ticket.kind === "bug" ? bugSign() : null,
    who ? el("span", {className: who.planned ? "row-who planned" : "row-who", text: who.label}) : null,
    meta,
    age ? el("span", {className: "row-age micro", text: age}) : null,
  ].filter(Boolean);
  const spoken = [
    stripBidi(ticket.key), stripBidi(ticket.title), stateWord,
    prio ? `${prio.word} priority` : "", ticket.kind === "bug" ? "Bug" : "",
    who?.spoken ?? "", subParts.map(p => p.text).join(", "), fullDate ? `Updated ${fullDate}` : "",
  ].filter(Boolean).join(", ");
  return {mark, facts, sub: renderSecondLine(subParts, Boolean(ctx.isDesktop)), spoken};
}

let browserMenuPop = null;
export function clearBrowserRowMenu() { if (!browserMenuPop) return; browserMenuPop.build = () => []; browserMenuPop.clear(); }

async function copyKeyText(key, announce) {
  try {
    if (navigator?.clipboard?.writeText) await navigator.clipboard.writeText(key);
    announce?.(`Copied ${key}`);
  } catch { announce?.(`Could not copy ${key}`); }
}

function anchorRect(elNode) {
  if (typeof elNode?.getBoundingClientRect !== "function") return {x: 0, y: 0, width: 0, height: 0};
  const r = elNode.getBoundingClientRect();
  const num = (v, lo, hi) => (Number.isFinite(v) ? Math.max(lo, Math.min(hi, v)) : 0);
  return {x: num(r.x ?? r.left, -10_000, 20_000), y: num(r.y ?? r.top, -10_000, 20_000), width: num(r.width, 0, 10_000), height: num(r.height, 0, 10_000)};
}

function showBrowserRowMenu(anchorEl, ctx, build) {
  if (!globalThis.document?.body || typeof document.createElement("div").showPopover !== "function") return;
  browserMenuPop ??= new Popover({name: "row-menu-pop", label: "Ticket actions", edge: "right", announce: ctx.announce}, () => []);
  browserMenuPop.build = build;
  const prevPopup = anchorEl?.getAttribute?.("aria-haspopup") ?? null;
  browserMenuPop.bind(anchorEl);
  if (anchorEl && "popoverTargetElement" in anchorEl) anchorEl.popoverTargetElement = null;
  if (prevPopup) anchorEl.setAttribute("aria-haspopup", prevPopup);
  else anchorEl?.removeAttribute?.("aria-haspopup");
  browserMenuPop.open();
}

/** Open the Row 62 menu (native host menu on desktop; accessible Popover with Open & Copy key in browser). */
export function openRowMenu(ticket, anchorEl, ctx) {
  const action = rowMenuAction(ctx.host, {projectId: ticket.project_id, taskId: ticket.id, anchor: anchorRect(anchorEl)});
  if (action.mode === "host") { void action.ask().catch(() => {}); return action; }
  showBrowserRowMenu(anchorEl, ctx, () => [
    menuRow({key: "row-menu:open", title: "Open", isFirst: true}, () => { browserMenuPop.close(); ctx.onSelect(ticket, anchorEl); }),
    menuRow({key: "row-menu:copy", title: "Copy key", detail: stripBidi(ticket.key)}, () => {
      browserMenuPop.close();
      void copyKeyText(stripBidi(ticket.key), ctx.announce);
      anchorEl?.focus?.();
    }),
  ]);
  return action;
}

function rowButtonContent(button, ticket, ctx) {
  const {mark, facts, sub, spoken} = buildRowParts(ticket, ctx);
  button.setAttribute("aria-label", spoken);
  button.replaceChildren(...[
    el("span", {className: "row-key key", text: stripBidi(ticket.key)}),
    el("span", {className: "title", text: stripBidi(ticket.title)}),
    mark,
    facts.length ? el("span", {className: "row-facts"}, ...facts) : null,
    sub,
  ].filter(Boolean));
}

function findByClass(root, tag, cls) {
  return [...(root.querySelectorAll?.(tag) ?? [])].find(n => n.classes?.has(cls) || n.classList?.contains?.(cls)) ?? null;
}

/** Update an existing row element in place so focus and VoiceOver cursor never reset on live updates. */
export function patchTicketRow(li, ticket, ctx, rowIndex = null) {
  const scoped = scopedKey(ticket.project_id, ticket.id), key = `ticket:${scoped}`;
  const isTabStop = ctx.activeRowKey ? ctx.activeRowKey === key : rowIndex === 1;
  if (rowIndex !== null) li.setAttribute("aria-rowindex", String(rowIndex));
  li.dataset.ticketKey = scoped;
  li.classList?.toggle?.("is-checked", Boolean(ctx.isSelected?.(ticket)));
  const btn = findByClass(li, "button", "ticket");
  if (!btn) return li;
  if (ctx.selected === key) btn.setAttribute("aria-current", "true");
  else btn.removeAttribute("aria-current");
  if (ctx.shared) btn.setAttribute("tabindex", isTabStop ? "0" : "-1");
  const check = findByClass(li, "input", "row-checkbox");
  if (check) check.checked = Boolean(ctx.isSelected?.(ticket));
  rowButtonContent(btn, ticket, ctx);
  const more = findByClass(li, "button", "row-more");
  if (more) { more.setAttribute("aria-label", `Actions for ${stripBidi(ticket.key)}`); if (ctx.shared) more.setAttribute("tabindex", "-1"); }
  return li;
}

/** Create one accessible shared ticket row (`role="row"`, one grid tab stop via roving tabindex, and `⋯` menu). */
export function createTicketRow(ticket, ctx, rowIndex = null) {
  const scoped = scopedKey(ticket.project_id, ticket.id), key = `ticket:${scoped}`;
  const isChecked = Boolean(ctx.isSelected?.(ticket));
  const tabIndex = ctx.shared ? ((ctx.activeRowKey ? ctx.activeRowKey === key : rowIndex === 1) ? "0" : "-1") : null;
  const btn = el("button", {
    className: "row ticket",
    attrs: {type: "button", tabindex: tabIndex, "aria-current": ctx.selected === key ? "true" : null},
    data: {key},
    on: {
      click: event => (ctx.onRowClick ? ctx.onRowClick(ticket, event.currentTarget, event) : ctx.onSelect(ticket, event.currentTarget)),
      contextmenu: event => { event.preventDefault(); openRowMenu(ticket, event.currentTarget, ctx); },
      keydown: event => {
        if (event.shiftKey && event.key === "F10") { event.preventDefault(); openRowMenu(ticket, event.currentTarget, ctx); }
        else if (event.key === "ArrowRight") { event.preventDefault(); event.currentTarget.closest?.(".row-cell")?.querySelector?.(".row-more")?.focus?.(); }
      },
    },
  });
  rowButtonContent(btn, ticket, ctx);
  const more = el("button", {
    className: "row-more icon",
    attrs: {type: "button", tabindex: ctx.shared ? "-1" : null, "aria-label": `Actions for ${stripBidi(ticket.key)}`, "aria-haspopup": "menu"},
    data: {rowMenu: key},
    on: {
      click: event => { event.stopPropagation(); openRowMenu(ticket, event.currentTarget, ctx); },
      keydown: event => { if (event.key === "ArrowLeft") { event.preventDefault(); event.currentTarget.closest?.(".row-cell")?.querySelector?.(".row.ticket")?.focus?.(); } },
    },
  }, glyph("more"));
  const checkbox = ctx.selecting ? el("label", {className: "row-check"}, el("input", {
    className: "row-checkbox",
    attrs: {type: "checkbox", checked: isChecked, "aria-label": `Select ${stripBidi(ticket.key)}`},
    on: {change: () => ctx.onToggleSelect?.(ticket)},
  })) : null;
  const cell = el("div", {className: "row-cell", attrs: {role: "gridcell"}}, checkbox, btn, more);
  return el("li", {
    className: isChecked ? "ticket-item is-checked" : "ticket-item",
    attrs: {role: "row", ...(rowIndex !== null ? {"aria-rowindex": String(rowIndex)} : {})},
    data: {ticketKey: scoped},
  }, cell);
}
