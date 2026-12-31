/* Shared Ticket detail renderer (CL-864 T3: rows 24, 79, 80, 82, 89, 90, 98, 99, 101, 117, 120, 155).
 * Enforces "say each thing once", zero raw digests/IDs outside folded Details, and CL-757 external card placement below Links. */
import {renderFactEditBar, renderTicketEditActions} from "./detail-edit.js";
import {renderFilesPanel} from "./detail-files.js";
import {renderWorkPanel} from "./detail-work.js";
import {renderDetailLinks} from "./detail-links.js";
import {detailSegments, renderDetailSegments, ticketDetailSegments, ticketSegmentCounts} from "./detail-segments.js";
import {button, disclosure, el, note} from "./dom.js";
import {externalItemsCard} from "./integrations-card.js";
import {hideSourceTags} from "./integrations-filter.js";
import {selectNextStep} from "./next-step.js";
import {renderRichText} from "./rich-draw.js";
import {stripBidi} from "./rich-text.js";
import {scopedKey} from "./routes.js";
import {displayCategory} from "./tickets-view.js";
import {formatLocaleStamp} from "./web-helpers.js";

const formatDate = value => formatLocaleStamp(value);

function detailHeadBar(summary, ctx) {
  const keyText = stripBidi(summary.key);
  const keyEl = ctx.host?.hasStrip
    ? el("span", {className: "key", text: keyText})
    : button(keyText, () => ctx.onCopyKey?.(keyText), {className: "key detail-key-btn", data: {key: "detail:copy-key"}, attrs: {"aria-label": `Copy key ${keyText}`}});
  const nav = [
    ctx.canBack ? button("‹ Back", () => ctx.onBack?.(), {className: "detail-nav-btn", data: {key: "detail:back"}, attrs: {"aria-label": "Back to previous record"}}) : null,
    ctx.onMove ? button("‹", () => ctx.onMove(-1), {className: "detail-nav-btn", data: {key: "detail:prev"}, attrs: {"aria-label": "Previous ticket"}}) : null,
    ctx.onMove ? button("›", () => ctx.onMove(1), {className: "detail-nav-btn", data: {key: "detail:next"}, attrs: {"aria-label": "Next ticket"}}) : null,
    ctx.host?.owner?.active && ctx.host.can("note") && ctx.segment !== "notes"
      ? button("Write note", () => void ctx.host.ask("note", {project_id: summary.project_id, task_id: summary.id}).catch(() => ctx.onError?.("Could not open notes.")),
        {className: "link detail-note", data: {key: "detail:note"}, attrs: {"aria-haspopup": "dialog"}}) : null,
    ctx.onMenu ? button("⋯", event => ctx.onMenu(event.currentTarget), {className: "detail-nav-btn", data: {key: "detail:more"}, attrs: {"aria-label": "More ticket actions", "aria-haspopup": "menu"}}) : null,
    ctx.onClose ? button("✕", () => ctx.onClose(), {className: "detail-nav-btn", data: {key: "detail:close"}, attrs: {"aria-label": "Close details"}}) : null,
  ].filter(Boolean);
  return el("div", {className: "detail-head-meta"}, keyEl, nav.length ? el("div", {className: "detail-head-actions"}, ...nav) : null);
}

function epicName(summary, ctx) {
  const raw = summary.epic_id ? ctx.facetName?.("epics", summary.epic_id) : null;
  return raw && raw !== summary.epic_id ? stripBidi(raw) : "";
}

function canRunStepAction(step, ctx) {
  if (ctx.readOnly || !step.button || !ctx.host?.available || !ctx.onNextStepAction) return false;
  if (step.action === "open_request") return Boolean(step.target_id && (ctx.host.owner?.active || ctx.host.can?.("open_request")));
  if (!step.action || step.action === "open_ticket") return true;
  return Boolean(ctx.host.can?.(step.action.split(":")[0]));
}

function nextStepBar(detail, ctx) {
  const step = selectNextStep(detail.step, {
    statusName: detail.summary.status_name,
    statusReason: detail.status_reason ?? detail.summary.status_reason,
    now: ctx.now ?? Date.now(),
  });
  if (!step) return null;
  const actionBtn = canRunStepAction(step, ctx)
    ? button(step.button, event => ctx.onNextStepAction(step, event.currentTarget), {
      className: step.primary ? "primary" : "", data: {key: `next-step:${step.action ?? step.kind}`},
    })
    : null;
  return el("div", {className: "detail-next-step", data: {kind: step.kind}},
    el("p", {className: "next-step-text", text: step.sentence}), actionBtn);
}

function requestsSection(requests, ctx) {
  const rows = requests?.rows ?? [];
  if (!rows.length) return null;
  return el("section", {className: "detail-section detail-requests", attrs: {"aria-label": "Requests"}},
    el("h3", {text: "Requests"}),
    el("ul", {className: "detail-requests-list"}, ...rows.map(req => el("li", {className: "detail-request-row"},
      button(stripBidi(req.title), () => ctx.onOpenRequest?.(req), {className: "link", data: {key: `req:${req.id}`}}),
      el("span", {className: `micro ${req.status === "open" ? "change" : "quiet"}`, text: req.status === "open" ? "Open" : "Answered"})))),
    requests.has_more && ctx.onMoreRequests ? button("Load more requests", ctx.onMoreRequests, {data: {key: "requests:more"}}) : null);
}

function copyableFact(label, value, key, ctx) {
  if (!value) return null;
  return [
    el("dt", {text: label}),
    el("dd", {className: "detail-id-dd"}, el("code", {text: String(value)}),
      ctx.onCopyId ? button("Copy", () => ctx.onCopyId(String(value), label), {className: "link micro", data: {key: `copy:${key}`}, attrs: {"aria-label": `Copy ${label}`}}) : null),
  ];
}

function detailsDisclosure(detail, ctx) {
  const {summary, evidence} = detail;
  const reason = detail.status_reason;
  const reasonText = typeof reason === "string" ? reason : reason?.text
    ? [reason.text, reason.actor ? `by ${reason.actor}` : null, formatDate(reason.at)].filter(Boolean).join(" · ") : null;
  return disclosure({
    label: "Details", key: "detail:meta", expanded: Boolean(ctx.metaOpen),
    onToggle: (_, next) => ctx.onToggleMeta?.(next),
    content: () => {
      const list = el("dl", {className: "facts detail-meta-facts"});
      const plainPairs = [
        ["Kind", summary.kind], ["Readiness", summary.readiness],
        ["Created", formatDate(summary.created_at)], ["Entered Triage", formatDate(summary.entered_at)],
        ["Updated", formatDate(summary.updated_at)], ["Archived", summary.archived ? "Yes" : null],
        ["Status reason", reasonText],
        ["Earlier keys", detail.earlier_keys?.length ? detail.earlier_keys.join(", ") : null],
        ["Acceptance revision", detail.acceptance_revision ?? evidence?.acceptance_revision],
        ["Pending rules", detail.pending_rules],
        ["Revision", summary.revision],
      ];
      for (const [label, value] of plainPairs) if (value) list.append(el("dt", {text: label}), el("dd", {text: stripBidi(value)}));
      for (const item of [
        copyableFact("Evidence manifest", evidence?.manifest_id, "manifest", ctx),
        copyableFact("Evidence SHA-256", evidence?.sha256, "sha256", ctx),
        copyableFact("Ticket ID", summary.id, "ticket-id", ctx),
        copyableFact("Project ID", summary.project_id, "project-id", ctx),
      ].filter(Boolean)) list.append(...item);
      return [list];
    },
  });
}

const isSourceOpen = (key, ctx) => Boolean(ctx.openSources?.has?.(key) || (key.startsWith("source:brief:") && ctx.briefSourceOpen));

const richOpts = (sourceKey, ctx, isBrief = false) => ({
  baseHeadingLevel: 4, showSource: true, sourceKey, sourceOpen: isSourceOpen(sourceKey, ctx),
  onToggleSource: next => (ctx.onToggleSource ? ctx.onToggleSource(sourceKey, next) : isBrief && ctx.onToggleBriefSource?.(next)),
  onCopySource: isBrief || !ctx.host?.available || ctx.host.owner?.active ? ctx.onCopySource : null,
  onCopyUrl: ctx.onCopyUrl, handles: ctx.handles ?? null, onOpenLink: ctx.onOpenLink,
  onOpenMedia: ctx.onOpenMedia, allowHtml: Boolean(ctx.host?.can?.("html_blocks")),
});

function renderTicketSegment(detail, externalCard, ctx) {
  const briefNode = detail.brief ? renderRichText(detail.brief, richOpts(`source:brief:${detail.summary.id}`, ctx, true)) : null;
  const acceptanceNode = detail.acceptance?.length
    ? el("ol", {className: "acceptance"}, ...detail.acceptance.map((item, idx) =>
      el("li", {}, renderRichText(item.text, richOpts(`source:acceptance:${item.id ?? idx}`, ctx, false)))))
    : null;
  const linksNode = renderDetailLinks({
    detail, relations: ctx.state?.get?.("relations") ?? null,
    facetName: ctx.facetName, onOpenTicket: ctx.onOpenTicket, onMoreRelations: ctx.onMore ? () => ctx.onMore("relations") : null,
  });
  return [
    briefNode && el("section", {className: "detail-section", attrs: {"aria-label": "Brief"}}, el("h3", {text: "Brief"}), briefNode),
    acceptanceNode && el("section", {className: "detail-section", attrs: {"aria-label": "Acceptance"}}, el("h3", {text: "Acceptance"}), acceptanceNode),
    requestsSection(ctx.requests, ctx),
    linksNode,
    externalCard,
    detailsDisclosure(detail, ctx),
  ].filter(Boolean);
}

function renderActiveSegment(active, detail, externalCard, ctx) {
  if (active === "files") return [renderFilesPanel(ctx)];
  if (active === "work") return [renderWorkPanel({...ctx, detail})];
  if (active === "notes") {
    const custom = detailSegments.get("ticket", "notes");
    return custom ? [custom(ctx)] : [];
  }
  return renderTicketSegment(detail, externalCard, ctx);
}

function overflowMenu(summary, ctx) {
  if (!ctx.menuOpen) return null;
  const ask = (kind, payload) => () => { ctx.onToggleMenu?.(false); void ctx.host?.ask(kind, payload).catch(() => {}); };
  const items = ctx.host?.available
    ? [
      renderTicketEditActions(summary, {host: ctx.host, onIntent: () => ctx.onToggleMenu?.(false), onError: ctx.onError}),
      ctx.host.can("native_sheet") ? button("Open project settings", ask("native_sheet", {project_id: summary.project_id, sheet: "project_settings"}), {data: {key: "menu:settings"}}) : null,
    ].filter(Boolean)
    : [];
  if (!ctx.host?.available || ctx.host.owner?.active) {
    items.push(button("Copy key", () => {
      ctx.onToggleMenu?.(false);
      ctx.onCopyKey?.(stripBidi(summary.key));
    }, {data: {key: "menu:copy-key"}}));
  }
  return el("div", {className: "detail-overflow-menu", attrs: {role: "menu", "aria-label": "Ticket actions"}}, ...items);
}

/** Render the full shared Ticket detail (keeps `.ext-card` top-level when called without segment tabs for CL-757 tests). */
export function renderTicketDetail(detail, ctx = {}) {
  const {summary} = detail;
  const refs = detail.external_refs ?? summary.external_refs ?? [];
  const isOpen = !summary.archived && !["done", "canceled"].includes(displayCategory(summary));
  const externalCard = externalItemsCard(refs, {providers: detail.providers ?? ctx.providers, isOpen, cardKey: scopedKey(summary.project_id, summary.id)});
  const readOnly = Boolean(summary.trashed || ctx.archived);
  if (readOnly) ctx = {...ctx, readOnly, host: null, composer: null};
  const next = nextStepBar(detail, ctx);
  const readyInStep = next?.dataset.kind === "draft_with_brief" && Boolean(next.querySelector("button"));
  const facts = renderFactEditBar({...summary, tags: hideSourceTags(summary.tags ?? [], Boolean(externalCard))},
    {host: ctx.host, epicName: epicName(summary, ctx), onError: ctx.onError, readyInStep});
  return [detailHeadBar(summary, ctx), overflowMenu(summary, ctx), facts, next,
    ...ticketPanels(detail, ctx, externalCard)].filter(Boolean);
}

function ticketPanels(detail, ctx, externalCard) {
  const {summary} = detail;
  const active = summary.trashed ? "ticket" : ctx.segment ?? "ticket";
  const counts = ticketSegmentCounts({notes: ctx.counts?.notes, files: ctx.counts?.files ?? summary.file_count, work: ctx.counts?.work});
  const segBar = ctx.onSegment && !summary.trashed ? renderDetailSegments({kind: "ticket", active, counts, onSelect: ctx.onSegment}) : null;
  const bodyNodes = renderActiveSegment(active, detail, externalCard, ctx);
  const panels = segBar ? ticketDetailSegments.map(seg => el("div", {
    className: "detail-tabpanel",
    attrs: {role: "tabpanel", id: `detail-panel-${seg.id}`, "aria-labelledby": `detail-panel-tab-${seg.id}`, ...(seg.id === active ? {tabindex: "0"} : {hidden: true})},
  }, ...(seg.id === active ? bodyNodes : []))) : bodyNodes;
  return [segBar, ...panels];
}
