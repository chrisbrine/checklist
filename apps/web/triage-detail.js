/* Shared Triage details pane: orchestration status, purpose, Tickets/Notes/Batches/History segments and native group intents (CL-864 T6: rows 104-110). */
import {badge, button, disclosure, el, facts, note, paragraphs} from "./dom.js";
import {detailSegments, renderDetailSegments} from "./detail-segments.js";
import {aliases} from "./ticket-groups.js";
import {renderGroupMenu, renderGroupTicketRow} from "./epic-detail.js";
import {cleanText, formatDate, parseCount} from "./epics-view.js";
import {ticketStateMark} from "./glyphs.js";
import {scopedKey} from "./routes.js";
import {ticketReads} from "./ticket-routes.js";

const orchLabels = Object.freeze({
  active: "Orchestrating",
  recovery_required: "Recovery required",
  finished: "Finished",
  plan: "Plan",
});

/** Ask the desktop host to open the native New Triage sheet (never signs). */
export function openNewTriage(host, projectId) {
  if (!host?.can?.("group_form") || !projectId) return Promise.resolve(false);
  return host.ask("group_form", {project_id: projectId, group: "triage", form: "new"}).then(() => true);
}

/** Dispatch a native Triage `group_form` intent. Returns false when unsupported. */
export function requestTriageAction(host, triage, form) {
  if (!host?.can?.("group_form") || !triage?.project_id || !triage?.id || !triage?.revision) return Promise.resolve(false);
  return host.ask("group_form", {
    project_id: triage.project_id, group: "triage", group_id: triage.id, revision: String(triage.revision), form,
  }).then(() => true);
}

/** Build the desktop `⋯` action menu entries for a Triage (destructive/removing actions last in `--danger`). */
export function triageMenuItems(triage, host) {
  if (!host?.can?.("group_form")) return [];
  const archived = Boolean(triage?.archived);
  const activeOrch = triage?.orchestration?.state === "active";
  const items = [{id: "edit", label: "Edit…", danger: false, disabled: false}];
  if (!archived) {
    items.push({id: "members", label: "Members…", danger: false, disabled: false});
    items.push({id: "status", label: "Status for all…", danger: false, disabled: false});
    items.push({id: "orchestrate", label: "Orchestration…", danger: false, disabled: false});
    if (activeOrch) items.push({id: "finish", label: "Finish orchestration…", danger: true, disabled: false});
  }
  items.push({id: "archive", label: archived ? "Restore Triage…" : "Archive…", danger: !archived, disabled: !archived && activeOrch});
  return items;
}

/** Build the four read paths for a Triage's panels. */
export const triagePaths = Object.freeze({
  members: (project, triageId, cursor = null) => ticketReads.triages(project, {triageId}, cursor),
  notes: (project, triageId, cursor = null) => ticketReads.history(project, {triageId, kind: "message"}, cursor),
  batches: (project, triageId, cursor = null) => ticketReads.triageBatches(project, triageId, cursor),
  stays: (project, triageId, state = null, cursor = null) => ticketReads.triageStays(project, triageId, {state}, cursor),
  events: (project, triageId, cursor = null) => ticketReads.history(project, {triageId, kind: "event"}, cursor),
});

function buildTriageMenu(triage, ctx) {
  return renderGroupMenu({
    label: `Actions for ${cleanText(triage.key || triage.name)}`,
    menuLabel: "Triage actions",
    keyPrefix: "triage",
    items: triageMenuItems(triage, ctx.host).filter(item => item.id !== "orchestrate"),
    announce: ctx.announce,
    onPick: id => void Promise.resolve(ctx.onAction ? ctx.onAction(id, triage) : requestTriageAction(ctx.host, triage, id)).catch(() => {}),
  });
}

function renderStatusCounts(triage) {
  const counts = Array.isArray(triage?.status_counts) ? triage.status_counts : [];
  if (!counts.length) return null;
  return el("div", {className: "triage-counts", attrs: {"aria-label": "Member states"}},
    ...counts.map(entry => el("span", {className: "triage-count-chip"},
      ticketStateMark(aliases[entry.category] ?? entry.category, `${cleanText(entry.name)} ${parseCount(entry.count) ?? 0}`))));
}

function orchestrationState(triage) {
  const orch = triage?.orchestration;
  if (orch?.connection === "recovery_required") return orch.connection;
  return orch?.state || (triage?.orchestrator?.current ? "active" : "plan");
}

function renderOrchestrationLine(triage, ctx) {
  const orch = triage?.orchestration;
  const stateKey = orchestrationState(triage);
  const stateWord = orchLabels[stateKey] ?? cleanText(stateKey);
  const who = cleanText(triage?.orchestrator?.label) || (stateKey === "plan" ? null : "an agent");
  const progress = cleanText(orch?.progress || "");
  const parts = [who, progress].filter(Boolean).join(" · ");
  const canOrch = Boolean(ctx.host?.can?.("group_form") && !triage?.archived);
  return el("div", {className: "triage-orch-line"},
    badge(stateWord, stateKey === "active" ? "active" : stateKey === "recovery_required" ? "blocked" : "orchestrator"),
    parts ? el("span", {className: "small quiet triage-orch-progress", text: parts}) : null,
    canOrch ? button("Orchestration…", () => void Promise.resolve(ctx.onAction ? ctx.onAction("orchestrate", triage) : requestTriageAction(ctx.host, triage, "orchestrate")).catch(() => {}), {
      className: "quiet-button", data: {key: "triage:orch-open"},
    }) : null);
}

function groupMembersByStatus(rows) {
  const groups = new Map();
  for (const row of rows) {
    const label = cleanText(row.status_name || row.status_category || "Other");
    groups.set(label, [...(groups.get(label) ?? []), row]);
  }
  return [...groups.entries()];
}

/** Render the Triage Tickets panel (current members grouped by status). */
function renderTriageTicketsPanel(data = {}, ctx = {}) {
  if (data.error) return el("div", {className: "group-empty"}, note(cleanText(data.error), "warning"));
  const rows = Array.isArray(data.rows) ? data.rows : [];
  if (data.loading && !rows.length) return note("Loading member tickets…", "hint");
  if (!rows.length) return note("No tickets in this Triage.", "hint");
  const sections = groupMembersByStatus(rows).map(([label, items]) => el("section", {className: "triage-member-group"},
    el("h4", {text: `${label} · ${items.length}`}),
    el("ul", {className: "rows"}, ...items.map(ticket => renderGroupTicketRow(ticket, "triage-ticket", ctx.onOpenTicket)))));
  const more = data.hasMore ? el("div", {className: "pager"},
    button("Load more tickets", () => ctx.onMoreTickets?.(), {data: {key: "triage:tickets-more"}})) : null;
  return el("div", {className: "triage-panel"}, ...sections, more);
}

/** Render the Triage Notes panel (row 106: reading-only in browser, native strip focus on desktop). */
export function renderTriageNotesPanel(data = {}, ctx = {}) {
  const canWriteNote = Boolean(ctx.triage?.project_id && ctx.triage.id && ctx.host?.can?.("note") && (ctx.host.hasStrip || ctx.host.owner?.active));
  const topHint = canWriteNote
    ? el("div", {className: "triage-note-bar"},
      button("Write a note…", () => void ctx.host.ask("note", {project_id: ctx.triage.project_id, triage_id: ctx.triage.id}).catch(() => {}), {
        className: "quiet-button", data: {key: "triage:write-note"},
      }))
    : note("Triage notes are sent in the Checklist desktop app.", "hint");
  if (data.error) return el("div", {className: "triage-panel"}, topHint, note(cleanText(data.error), "warning"));
  const rows = Array.isArray(data.rows) ? data.rows : [];
  const list = rows.length
    ? el("ul", {className: "records"}, ...rows.map(row => el("li", {className: "record"},
      el("div", {className: "record-head"},
        el("span", {className: "record-title", text: cleanText(row.actor || "an agent")}),
        row.occurred_at ? el("span", {className: "micro quiet", text: formatDate(row.occurred_at)}) : null,
        row.delivery_state ? badge(cleanText(row.delivery_state.replaceAll("_", " ")), "neutral") : null),
      el("p", {className: "excerpt", text: cleanText(row.text_preview || row.text || "")}))))
    : note("No Triage notes yet.", "hint");
  const more = data.hasMore ? el("div", {className: "pager"},
    button("Load more notes", () => ctx.onMoreNotes?.(), {data: {key: "triage:notes-more"}})) : null;
  return el("div", {className: "triage-panel"}, topHint, list, more);
}

/** Render the Triage Batches panel (row 105: frozen/open review batches, clicking opens read-only Batch view). */
function renderTriageBatchesPanel(data = {}, ctx = {}) {
  if (data.unavailable) return note("Review batches are not available from this server yet.", "hint");
  if (data.error) return note(cleanText(data.error), "warning");
  const rows = Array.isArray(data.rows) ? data.rows : [];
  if (!rows.length) return note("No batches recorded for this Triage.", "hint");
  const list = el("ul", {className: "rows"}, ...rows.map(batch => {
    const count = parseCount(batch.member_count) ?? 0;
    const label = cleanText(batch.name) || "Review batch";
    const meta = [cleanText(batch.phase), `${count} ${count === 1 ? "ticket" : "tickets"}`, formatDate(batch.created_at)].filter(Boolean).join(" · ");
    return el("li", {},
      el("button", {
        className: "row batch-row", attrs: {type: "button"},
        data: {key: `batch:${scopedKey(batch.project_id, batch.id)}`},
        on: {click: event => ctx.onOpenBatch?.(batch, event.currentTarget)},
      },
      el("span", {className: "batch-row-title", text: label}),
      badge(cleanText(batch.state), batch.state === "completed" ? "done" : "review"),
      el("span", {className: "micro quiet batch-row-meta", text: meta})));
  }));
  const more = data.hasMore ? el("div", {className: "pager"},
    button("Load more batches", () => ctx.onMoreBatches?.(), {data: {key: "triage:batches-more"}})) : null;
  return el("div", {className: "triage-panel"}, list, more);
}

/** Render the Triage History panel (row 104: current and past member stay intervals with actors and reasons). */
function renderTriageHistoryPanel(data = {}, ctx = {}) {
  const stayFilter = data.stayState || "all";
  const filterBar = el("div", {className: "segments", attrs: {role: "group", "aria-label": "Membership stay filter"}},
    ...[["all", "All stays"], ["current", "Current"], ["past", "Past"]].map(([id, label]) =>
      button(label, () => ctx.onStayFilter?.(id === "all" ? null : id), {
        attrs: {"aria-pressed": stayFilter === id ? "true" : "false"}, data: {key: `triage:stays:${id}`},
      })));
  if (data.unavailable) return el("div", {className: "triage-panel"}, filterBar, note("Membership history is not available from this server yet.", "hint"));
  if (data.error) return el("div", {className: "triage-panel"}, filterBar, note(cleanText(data.error), "warning"));
  const stays = Array.isArray(data.stays) ? data.stays : [];
  const list = stays.length
    ? el("ul", {className: "records"}, ...stays.map(stay => {
      const ticket = stay.ticket;
      const heading = ticket
        ? button(`${cleanText(ticket.key)} · ${cleanText(ticket.title)}`, () => ctx.onOpenTicket?.(ticket), {className: "link stay-ticket"})
        : el("span", {className: "record-title", text: "Unavailable ticket"});
      const actor = cleanText(stay.actor) || "an agent";
      const timeline = [
        stay.joined_at ? `Joined ${formatDate(stay.joined_at)}` : null,
        stay.exited_at ? `Left ${formatDate(stay.exited_at)}` : "Current member",
        `By ${actor}`,
      ].filter(Boolean).join(" · ");
      return el("li", {className: "record stay-record"},
        el("div", {className: "record-head"}, heading),
        el("p", {className: "micro quiet", text: timeline}),
        stay.join_reason ? el("p", {className: "small", text: `Joined: ${cleanText(stay.join_reason)}`}) : null,
        stay.exit_reason ? el("p", {className: "small quiet", text: `Left: ${cleanText(stay.exit_reason)}`}) : null);
    }))
    : note("No membership stays recorded.", "hint");
  const more = data.hasMore ? el("div", {className: "pager"},
    button("Load more history", () => ctx.onMoreStays?.(), {data: {key: "triage:stays-more"}})) : null;
  return el("div", {className: "triage-panel"}, filterBar, list, more);
}

/** Register Triage segment renderers with T0's shared `detailSegments` registry. */
function registerTriageSegments(registry = detailSegments) {
  registry.register("triage", "tickets", renderTriageTicketsPanel);
  registry.register("triage", "notes", renderTriageNotesPanel);
  registry.register("triage", "batches", renderTriageBatchesPanel);
  registry.register("triage", "history", renderTriageHistoryPanel);
}

registerTriageSegments();

/** Render the complete shared Triage details pane (rows 104-110). */
export function renderTriageDetail(triage, ctx = {}) {
  const active = ctx.segment || "tickets";
  const keyText = cleanText(triage.key);
  const titleText = cleanText(triage.name || keyText || "Triage");
  const headTools = el("div", {className: "group-head-tools"},
    buildTriageMenu(triage, ctx),
    ctx.onClose ? button("✕", () => ctx.onClose(), {className: "icon", attrs: {"aria-label": "Close details"}, data: {key: "triage:close"}}) : null);
  const head = el("header", {className: "group-detail-head"},
    el("div", {className: "group-head-top"}, el("span", {className: "key", text: keyText}), triage.archived ? badge("Archived", "neutral") : null, headTools),
    el("h2", {className: "group-detail-title", text: titleText, attrs: {tabindex: -1}}));
  const counts = {
    tickets: parseCount(triage.member_count),
    notes: parseCount(ctx.counts?.notes),
    batches: parseCount(ctx.counts?.batches),
    history: parseCount(ctx.counts?.history),
  };
  const tabs = renderDetailSegments({kind: "triage", active, counts, panelIdPrefix: "triage-panel", onSelect: ctx.onSegment});
  const renderer = detailSegments.get("triage", active) ?? renderTriageTicketsPanel;
  const panelBody = el("div", {
    className: "triage-segment-body",
    attrs: {role: "tabpanel", id: `triage-panel-${active}`, "aria-labelledby": `triage-panel-tab-${active}`},
  }, active === "notes" && ctx.notesPanel ? ctx.notesPanel() : renderer(ctx.panels?.[active] ?? {}, {...ctx, triage}));
  const details = disclosure({
    label: "Details", key: "triage:details", expanded: Boolean(ctx.detailsOpen),
    onToggle: (_k, next) => ctx.onToggleDetails?.(next),
    content: () => [facts([
      ["Triage ID", cleanText(triage.id)],
      ["Revision", cleanText(triage.revision)],
      ["Created", formatDate(triage.created_at)],
      ["Connection", cleanText(triage.orchestration?.connection || "")],
    ])],
  });
  return el("article", {className: "group-detail triage-detail", attrs: {role: "region", "aria-label": titleText}},
    head,
    renderOrchestrationLine(triage, ctx),
    renderStatusCounts(triage),
    triage.purpose ? el("section", {className: "group-section"}, el("h3", {text: "Purpose"}), paragraphs(cleanText(triage.purpose))) : null,
    tabs, panelBody, details);
}
