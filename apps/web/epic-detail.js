/* Shared Epic details pane: head, brief, whole-catalog progress, Open/Closed tickets and native group intents (CL-864 T6: rows 111-116). */
import {badge, button, disclosure, el, facts, note, paragraphs} from "./dom.js";
import {displayCategory} from "./ticket-groups.js";
import {cleanText, formatDate, renderEpicProgress} from "./epics-view.js";
import {glyph, ticketStateMark} from "./glyphs.js";
import {Popover, menuRow} from "./popover.js";
import {scopedKey} from "./routes.js";
import {ticketReads} from "./ticket-routes.js";

const epicSurfaces = Object.freeze([
  Object.freeze({id: "open", label: "Open", filterSurface: "tickets"}),
  Object.freeze({id: "closed", label: "Closed", filterSurface: "archived"}),
]);

/** Build the ticket list read path for an Epic's Open or Closed tickets. */
export function epicTicketsPath(projectId, epicId, surface = "open", cursor = null) {
  const archived = surface === "closed";
  return ticketReads.tickets(projectId, {epic: scopedKey(projectId, epicId), archived}, cursor, {facets: "none"});
}

/** Build the full Epic detail read path (`?epic_id=` returns full `brief`). */
export function epicDetailPath(projectId, epicId) {
  return ticketReads.epics(projectId, {epicId});
}

/** Dispatch a native Epic `group_form` or `new_ticket` intent. Returns false when unsupported. */
export function requestEpicAction(host, epic, form) {
  if (!host || !epic?.project_id || !epic?.id) return Promise.resolve(false);
  if (form === "new_ticket") {
    if (!host.can("new_ticket")) return Promise.resolve(false);
    return host.ask("new_ticket", {project_id: epic.project_id, epic_id: epic.id}).then(() => true);
  }
  if (!host.can("group_form") || !epic.revision) return Promise.resolve(false);
  return host.ask("group_form", {
    project_id: epic.project_id, group: "epic", group_id: epic.id, revision: String(epic.revision), form,
  }).then(() => true);
}

/** Compute the desktop `⋯` menu entries for an Epic (removing/archiving comes last in `--danger`). */
export function epicMenuItems(epic, host) {
  if (!host?.can?.("group_form")) return [];
  const archived = Boolean(epic?.archived);
  const items = [{id: "edit", label: "Edit…", danger: false}];
  if (!archived) {
    if (host.can("new_ticket")) items.push({id: "new_ticket", label: "New ticket…", danger: false});
    items.push({id: "move_in", label: "Move tickets here…", danger: false});
    items.push({id: "move_out", label: "Move tickets out…", danger: false});
  }
  items.push({id: "archive", label: archived ? "Restore Epic…" : "Archive…", danger: !archived});
  if (host.owner?.active) items.push({id: "delete", label: "Delete unused Epic…", danger: true});
  return items;
}

/** Render a desktop `⋯` popover action menu (or inline fallback when Popover is absent). */
export function renderGroupMenu({label, menuLabel, keyPrefix, items, onPick, announce}) {
  if (!items.length) return null;
  const trigger = button("⋯", () => {}, {
    className: "icon group-menu-trigger",
    attrs: {"aria-label": label},
    data: {key: `${keyPrefix}:menu`},
  });
  if (typeof Popover === "function" && globalThis.document?.body) {
    const pop = new Popover({name: "group-actions-pop", label: menuLabel, edge: "right", announce: announce ?? (() => {})}, () =>
      items.map((item, idx) => {
        const row = menuRow({key: `${keyPrefix}:action:${item.id}`, title: item.label, isDanger: item.danger, isFirst: idx === 0}, () => {
          if (item.disabled) return;
          pop.close();
          onPick(item.id);
        });
        if (item.disabled) row.setAttribute("disabled", "");
        return row;
      }));
    return pop.bind(trigger);
  }
  return el("div", {className: "group-inline-actions"}, ...items.map(item =>
    button(item.label, () => onPick(item.id), {
      className: item.danger ? "group-action danger" : "group-action",
      attrs: {disabled: Boolean(item.disabled)},
      data: {key: `${keyPrefix}:action:${item.id}`},
    })));
}

function runAction(ctx, epic, id) {
  const requested = ctx.onAction ? ctx.onAction(id, epic) : requestEpicAction(ctx.host, epic, id);
  void Promise.resolve(requested).catch(() => ctx.announce?.("Could not open this action."));
}

function buildActionMenu(epic, ctx, items) {
  return renderGroupMenu({
    label: `Actions for ${cleanText(epic.key || epic.title)}`,
    menuLabel: "Epic actions",
    keyPrefix: "epic",
    items: ctx.host?.owner ? items : items.filter(item => item.id !== "new_ticket"),
    announce: ctx.announce,
    onPick: id => runAction(ctx, epic, id),
  });
}

function renderHead(epic, ctx) {
  const keyText = cleanText(epic.key);
  const titleText = cleanText(epic.title || epic.name || keyText);
  const isDesktop = Boolean(ctx.host?.hasStrip);
  const keyNode = !isDesktop && keyText
    ? button(keyText, () => ctx.onCopyKey?.(keyText), {
      className: "key-copy key", attrs: {"aria-label": `Copy key ${keyText}`}, data: {key: "epic:copy-key"},
    })
    : el("span", {className: "key", text: keyText});
  const items = epicMenuItems(epic, ctx.host);
  const nav = el("div", {className: "group-head-tools"},
    !ctx.host?.owner && items.some(item => item.id === "new_ticket") ? button("New ticket", () => runAction(ctx, epic, "new_ticket"),
      {className: "link", data: {key: "epic:action:new_ticket"}}) : null,
    ctx.onPrev ? button("‹", () => ctx.onPrev(), {className: "icon", attrs: {"aria-label": "Previous"}, data: {key: "epic:prev"}}) : null,
    ctx.onNext ? button("›", () => ctx.onNext(), {className: "icon", attrs: {"aria-label": "Next"}, data: {key: "epic:next"}}) : null,
    buildActionMenu(epic, ctx, items),
    ctx.onClose ? button("✕", () => ctx.onClose(), {className: "icon", attrs: {"aria-label": "Close details"}, data: {key: "epic:close"}}) : null);
  return el("header", {className: "group-detail-head"},
    el("div", {className: "group-head-top"}, keyNode, epic.archived ? badge("Archived", "neutral") : null, nav),
    el("h2", {className: "group-detail-title", text: titleText, attrs: {tabindex: -1}}));
}

function renderSurfaceSwitch(activeSurface, onSurface) {
  return el("div", {className: "segments", attrs: {role: "group", "aria-label": "Epic ticket state"}},
    ...epicSurfaces.map(item => button(item.label, () => onSurface?.(item.id), {
      attrs: {"aria-pressed": activeSurface === item.id ? "true" : "false"},
      data: {key: `epic:surface:${item.id}`},
    })));
}

function stateKeyFor(ticket) {
  const cat = displayCategory(ticket);
  if (cat === "queued" && ticket.readiness === "ready") return "ready";
  return cat;
}

/** Render one clickable member ticket row inside an Epic or Triage detail pane. */
export function renderGroupTicketRow(ticket, keyPrefix, onOpenTicket) {
  const key = cleanText(ticket.key);
  const title = cleanText(ticket.title);
  const assignee = cleanText(ticket.actual_assignee || ticket.planned_assignee || "");
  return el("li", {},
    el("button", {
      className: "row group-ticket-row",
      attrs: {type: "button"},
      data: {key: `${keyPrefix}:${scopedKey(ticket.project_id, ticket.id)}`},
      on: {click: event => onOpenTicket?.(ticket, event.currentTarget)},
    },
    ticketStateMark(stateKeyFor(ticket), cleanText(ticket.status_name || "")),
    el("span", {className: "key", text: key}),
    el("span", {className: "group-ticket-title", text: title}),
    assignee ? el("span", {className: "micro quiet group-ticket-assignee", text: assignee}) : null));
}

function renderTicketsSection(ticketsState, ctx) {
  const surface = ticketsState?.surface === "closed" ? "closed" : "open";
  const rows = Array.isArray(ticketsState?.rows) ? ticketsState.rows : [];
  let content;
  if (ticketsState?.error) {
    content = el("div", {className: "group-empty"},
      note(cleanText(ticketsState.error), "warning"),
      ctx.onRetryTickets ? button("Try now", () => ctx.onRetryTickets(), {data: {key: "epic:tickets-retry"}}) : null);
  } else if (ticketsState?.loading && !rows.length) {
    content = note("Loading tickets…", "hint");
  } else if (!rows.length) {
    content = note(surface === "closed" ? "No closed tickets in this Epic." : "No open tickets in this Epic.", "hint");
  } else {
    content = el("ul", {className: "rows"}, ...rows.map(row => renderGroupTicketRow(row, "epic-ticket", ctx.onOpenTicket)));
  }
  const more = ticketsState?.hasMore
    ? el("div", {className: "pager"},
      button(ticketsState.loadingMore ? "Loading…" : "Load more tickets", () => ctx.onMoreTickets?.(), {
        attrs: {disabled: Boolean(ticketsState.loadingMore)}, data: {key: "epic:tickets-more"},
      }))
    : null;
  return el("section", {className: "group-section", attrs: {"aria-label": "Epic tickets"}},
    el("div", {className: "group-section-head"}, el("h3", {text: "Tickets"}), renderSurfaceSwitch(surface, ctx.onSurface)),
    content, more);
}

function renderDetailsDisclosure(epic, ctx) {
  const expanded = Boolean(ctx.detailsOpen);
  const pairs = [
    ["Status", cleanText(epic.archived ? `Archived · ${epic.status || "archived"}` : epic.status || "active")],
    ["Revision", cleanText(epic.revision)],
    ["Epic ID", cleanText(epic.id)],
    ["Created", formatDate(epic.created_at)],
  ];
  return disclosure({
    label: "Details",
    key: "epic:details",
    expanded,
    onToggle: (_key, next) => ctx.onToggleDetails?.(next),
    content: () => [
      facts(pairs),
      ctx.onCopyId ? button("Copy ID", () => ctx.onCopyId(epic.id), {className: "quiet-button", data: {key: "epic:copy-id"}}) : null,
    ],
  });
}

/** Render the shared Epic details pane with head, progress, brief, Open/Closed tickets and folded Details (rows 111-116). */
export function renderEpicDetail(epic, ctx = {}) {
  const briefText = cleanText(epic?.brief || epic?.summary || "");
  const titleText = cleanText(epic?.title || epic?.name || epic?.key || "Epic");
  return el("article", {className: "group-detail epic-detail", attrs: {role: "region", "aria-label": titleText}},
    renderHead(epic, ctx),
    el("div", {className: "epic-detail-progress"}, renderEpicProgress(epic)),
    briefText ? el("section", {className: "group-section"}, el("h3", {text: "Brief"}), paragraphs(briefText)) : null,
    renderTicketsSection(ctx.tickets ?? {}, ctx),
    renderDetailsDisclosure(epic, ctx));
}
