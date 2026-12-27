/* Shared Ticket detail renderer (CL-864 T3: rows 24, 79, 80, 82, 89, 90, 98, 99, 101, 117, 120, 155).
 * Enforces "say each thing once", zero raw digests/IDs outside folded Details, and CL-757 external card placement below Links. */
import {renderDetailLinks} from "./detail-links.js";
import {detailSegments, renderDetailSegments, ticketDetailSegments, ticketSegmentCounts} from "./detail-segments.js";
import {button, disclosure, el, facts, note} from "./dom.js";
import {ticketStateMark} from "./glyphs.js";
import {externalItemsCard} from "./integrations-card.js";
import {hideSourceTags} from "./integrations-filter.js";
import {attachmentItem, mediaCards} from "./media-view.js";
import {selectNextStep} from "./next-step.js";
import {renderRichText} from "./rich-draw.js";
import {stripBidi} from "./rich-text.js";
import {scopedKey} from "./routes.js";
import {isTestResultFileName, renderSubmissionResults} from "./test-results.js";
import {displayCategory} from "./tickets-view.js";

const priorityLabels = {urgent: "↑ Urgent", high: "↑ High", normal: "Normal", low: "Low"};

function formatDate(value) {
  if (!value) return null;
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? String(value) : date.toLocaleString();
}

function humanSize(bytes) {
  const num = Number(bytes);
  if (!Number.isFinite(num) || num < 0) return null;
  if (num < 1024) return `${num} B`;
  if (num < 1024 * 1024) return `${(num / 1024).toFixed(1)} KB`;
  return `${(num / (1024 * 1024)).toFixed(1)} MB`;
}

function detailHeadBar(summary, ctx) {
  const keyText = stripBidi(summary.key);
  const keyEl = ctx.host?.hasStrip
    ? el("span", {className: "key", text: keyText})
    : button(keyText, () => ctx.onCopyKey?.(keyText), {className: "key detail-key-btn", data: {key: "detail:copy-key"}, attrs: {"aria-label": `Copy key ${keyText}`}});
  const nav = [
    ctx.canBack ? button("‹ Back", () => ctx.onBack?.(), {className: "detail-nav-btn", data: {key: "detail:back"}, attrs: {"aria-label": "Back to previous record"}}) : null,
    ctx.onMove ? button("‹", () => ctx.onMove(-1), {className: "detail-nav-btn", data: {key: "detail:prev"}, attrs: {"aria-label": "Previous ticket"}}) : null,
    ctx.onMove ? button("›", () => ctx.onMove(1), {className: "detail-nav-btn", data: {key: "detail:next"}, attrs: {"aria-label": "Next ticket"}}) : null,
    ctx.onMenu ? button("⋯", event => ctx.onMenu(event.currentTarget), {className: "detail-nav-btn", data: {key: "detail:more"}, attrs: {"aria-label": "More ticket actions", "aria-haspopup": "menu"}}) : null,
    ctx.onClose ? button("✕", () => ctx.onClose(), {className: "detail-nav-btn", data: {key: "detail:close"}, attrs: {"aria-label": "Close details"}}) : null,
  ].filter(Boolean);
  return el("div", {className: "detail-head-meta"}, keyEl, nav.length ? el("div", {className: "detail-head-actions"}, ...nav) : null);
}

function factChip(label, what, ctx, tone = "") {
  if (!label && !ctx.host?.can("ticket_change")) return null;
  const fallback = {assignee: "Assign…", epic: "Epic…", tags: "Tag…", priority: "Priority…"}[what] ?? "";
  const text = label || fallback;
  if (!text) return null;
  if (ctx.host?.can("ticket_change")) {
    return button(text, event => ctx.onFactChange?.(what, event.currentTarget), {
      className: `detail-fact-btn ${tone}`.trim(), data: {key: `fact:${what}`},
    });
  }
  return el("span", {className: `detail-fact-text ${tone}`.trim(), text});
}

function epicName(summary, ctx) {
  const raw = summary.epic_id ? ctx.facetName?.("epics", summary.epic_id) : null;
  return raw && raw !== summary.epic_id ? stripBidi(raw) : "";
}

function factLine(summary, ctx, hasExternal) {
  const stateNode = ticketStateMark(displayCategory(summary), stripBidi(summary.status_name));
  const stateEl = ctx.host?.can("ticket_change")
    ? el("button", {className: "detail-fact-btn", attrs: {type: "button"}, data: {key: "fact:status"}, on: {click: e => ctx.onFactChange?.("status", e.currentTarget)}}, stateNode)
    : stateNode;
  const urgent = summary.priority === "urgent" || summary.priority === "high";
  const assignee = stripBidi(summary.actual_assignee || summary.planned_assignee || "");
  const visibleTags = hideSourceTags(summary.tags ?? [], hasExternal).map(t => stripBidi(t.name)).filter(Boolean);
  const tagNodes = visibleTags.length ? visibleTags.map(name => el("span", {className: "detail-tag micro", text: name})) : [factChip("", "tags", ctx, "quiet")];
  return el("div", {className: "detail-facts-line"}, stateEl,
    factChip(priorityLabels[summary.priority] ?? null, "priority", ctx, urgent ? "change" : "quiet"),
    factChip(assignee, "assignee", ctx, !summary.actual_assignee && summary.planned_assignee ? "quiet" : ""),
    factChip(epicName(summary, ctx), "epic", ctx, "quiet"),
    ...tagNodes.filter(Boolean));
}

function canRunStepAction(step, ctx) {
  if (!step.button || !ctx.host?.available || !ctx.onNextStepAction) return false;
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
      el("span", {className: `micro ${req.status === "open" ? "change" : "quiet"}`, text: req.status === "open" ? "Open" : "Answered"})))));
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

function fileStateText(row) {
  if (row.cleaned_at) return `Cleaned on ${formatDate(row.cleaned_at)}`;
  if (row.availability && row.availability !== "available") return `Unavailable (${row.availability})`;
  return null;
}

function earlierFilesDisclosure(ctx) {
  const earlierRows = ctx.earlierFiles?.rows ?? [];
  if (!earlierRows.length) return null;
  return disclosure({
    label: `Earlier files (${earlierRows.length})`, key: "files:earlier", expanded: Boolean(ctx.earlierOpen),
    onToggle: (_, next) => ctx.onToggleEarlier?.(next),
    content: () => [el("ul", {className: "records"}, ...earlierRows.map(f => el("li", {className: "record"},
      el("div", {className: "record-head"}, el("span", {className: "record-title", text: stripBidi(f.name)}),
        f.size ? el("span", {className: "micro quiet", text: humanSize(f.size)}) : null),
      f.description ? el("p", {className: "small quiet", text: stripBidi(f.description)}) : null,
      f.reason ? note(stripBidi(f.reason), "small quiet") : null)))],
  });
}

function fileRowNode(row, item, card, ctx) {
  const issue = fileStateText(row), meta = [humanSize(row.size), row.description ? stripBidi(row.description) : null].filter(Boolean).join(" · ");
  const textBtn = !issue && item?.textKind && item?.path && ctx.onInspectText
    ? button(isTestResultFileName(row.display_name) ? "Read & inspect" : "Inspect text", e => ctx.onInspectText(item, e.currentTarget), {className: "link", data: {key: `text:${row.id}`}}) : null;
  return el("li", {className: "record"},
    el("div", {className: "record-head"}, el("span", {className: "record-title", text: stripBidi(row.display_name)}),
      row.kept === false ? el("span", {className: "micro quiet", text: "Original removed"}) : null),
    meta ? el("p", {className: "small quiet", text: meta}) : null,
    issue ? note(issue, "warning small") : card, textBtn);
}

function renderFilesSegment(ctx) {
  const custom = detailSegments.get("ticket", "files");
  if (custom) return [custom(ctx)];
  const attState = ctx.state?.get?.("attachments"), rows = attState?.rows ?? [];
  const items = rows.map(row => attachmentItem(row, ctx.media?.selector)), cards = ctx.media ? mediaCards(items, ctx.media) : [];
  const emptyNote = attState?.error ? null : note(attState?.status === "ready" ? "No files linked." : "Loading files…", "hint");
  const list = rows.length ? el("ul", {className: "records"}, ...rows.map((row, idx) => fileRowNode(row, items[idx], cards[idx], ctx))) : emptyNote;
  const moreBtn = attState?.next && ctx.onMore
    ? button(attState.status === "loading" ? "Loading…" : "Load more", () => ctx.onMore("attachments"), {data: {key: "more:attachments"}}) : null;
  return [el("section", {className: "detail-section", attrs: {"aria-label": "Files"}}, attState?.error ? note(attState.error, "warning") : null, list, moreBtn, earlierFilesDisclosure(ctx))];
}

function submissionsList(subState, ctx) {
  const rows = subState?.rows ?? [];
  const items = rows.length ? el("ul", {className: "records"}, ...rows.map(r => el("li", {className: "record"},
    el("div", {className: "record-head"}, el("span", {className: "record-title", text: [r.kind ? stripBidi(r.kind) : "Submission", r.author ? stripBidi(r.author) : null].filter(Boolean).join(" · ")}),
      r.is_current ? el("span", {className: "micro accept", text: "Current"}) : null),
    el("p", {className: "small quiet", text: [formatDate(r.created_at), r.check_count ? `${r.check_count} checks` : null, r.file_count ? `${r.file_count} files` : null].filter(Boolean).join(" · ")})))) : null;
  const moreBtn = subState?.next && ctx.onMoreWork
    ? button(subState.status === "loading" ? "Loading…" : "Load more", ctx.onMoreWork, {data: {key: "more:submissions"}}) : null;
  return items || moreBtn ? el("section", {className: "detail-section", attrs: {"aria-label": "Submissions"}}, el("h3", {text: "Submissions"}), items, moreBtn) : null;
}

function renderWorkSegment(ctx) {
  const custom = detailSegments.get("ticket", "work");
  if (custom) return [custom(ctx)];
  const subState = ctx.submissions, errBox = subState?.error
    ? el("section", {className: "detail-section", attrs: {"aria-label": "Work status"}},
      note(subState.error, "warning"), ctx.onRetryWork ? button("Retry", ctx.onRetryWork, {data: {key: "work:retry"}}) : null) : null;
  const activeSub = ctx.selectedSubmissionId && ctx.submission?.summary?.id !== ctx.selectedSubmissionId ? null : ctx.submission;
  const sub = renderSubmissionResults(activeSub, {onInspectFile: ctx.onInspectSubmissionFile});
  const empty = sub || errBox ? null : note(ctx.submissionLoading || subState?.status === "loading" ? "Loading work…" : "No submission results recorded yet.", "hint");
  return [errBox, sub ?? empty, submissionsList(subState, ctx), ...(ctx.legacyWorkSections?.() ?? [])].filter(Boolean);
}

const isSourceOpen = (key, ctx) => Boolean(ctx.openSources?.has?.(key) || (key.startsWith("source:brief:") && ctx.briefSourceOpen));

const richOpts = (sourceKey, ctx, isBrief = false) => ({
  baseHeadingLevel: 4, showSource: true, sourceKey, sourceOpen: isSourceOpen(sourceKey, ctx),
  onToggleSource: next => (ctx.onToggleSource ? ctx.onToggleSource(sourceKey, next) : isBrief && ctx.onToggleBriefSource?.(next)),
  onCopySource: isBrief || !ctx.host?.available ? ctx.onCopySource : null,
  onCopyUrl: ctx.onCopyUrl, handles: ctx.handles ?? null, onOpenLink: ctx.onOpenLink,
  onOpenMedia: ctx.onOpenMedia, allowHtml: Boolean(ctx.host?.can?.("html_blocks")),
});

function renderTicketSegment(detail, externalCard, ctx) {
  const briefNode = detail.brief ? renderRichText(detail.brief, richOpts(`source:brief:${detail.summary.id}`, ctx, true)) : note("No brief.", "hint");
  const acceptanceNode = detail.acceptance?.length
    ? el("ol", {className: "acceptance"}, ...detail.acceptance.map((item, idx) =>
      el("li", {}, renderRichText(item.text, richOpts(`source:acceptance:${item.id ?? idx}`, ctx, false)))))
    : note("No acceptance criteria.", "hint");
  const linksNode = renderDetailLinks({
    detail, relations: ctx.state?.get?.("relations") ?? null,
    facetName: ctx.facetName, onOpenTicket: ctx.onOpenTicket, onMoreRelations: ctx.onMore ? () => ctx.onMore("relations") : null,
  });
  return [
    el("section", {className: "detail-section", attrs: {"aria-label": "Brief"}}, el("h3", {text: "Brief"}), briefNode),
    el("section", {className: "detail-section", attrs: {"aria-label": "Acceptance"}}, el("h3", {text: "Acceptance"}), acceptanceNode),
    requestsSection(ctx.requests, ctx),
    linksNode,
    externalCard,
    detailsDisclosure(detail, ctx),
  ].filter(Boolean);
}

function renderActiveSegment(active, detail, externalCard, ctx) {
  if (active === "files") return renderFilesSegment(ctx);
  if (active === "work") return renderWorkSegment(ctx);
  if (active === "notes") {
    const custom = detailSegments.get("ticket", "notes");
    return custom ? [custom(ctx)] : (ctx.legacyNotesSections?.() ?? []);
  }
  return renderTicketSegment(detail, externalCard, ctx);
}

function overflowMenu(summary, ctx) {
  if (!ctx.menuOpen) return null;
  const ask = (kind, payload) => () => { ctx.onToggleMenu?.(false); void ctx.host?.ask(kind, payload).catch(() => {}); };
  const items = ctx.host?.available
    ? [
      ctx.host.can("ticket_form") ? button("Edit…", ask("ticket_form", {project_id: summary.project_id, task_id: summary.id, revision: summary.revision, form: "title"}), {data: {key: "menu:edit"}}) : null,
      ctx.host.can("ticket_form") ? button("Links…", ask("ticket_form", {project_id: summary.project_id, task_id: summary.id, revision: summary.revision, form: "links"}), {data: {key: "menu:links"}}) : null,
      ctx.host.can("native_sheet") ? button("Open project settings", ask("native_sheet", {project_id: summary.project_id, sheet: "project_settings"}), {data: {key: "menu:settings"}}) : null,
      ctx.host.can("native_page") ? button("Show in the native page", ask("native_page", {project_id: summary.project_id, page: "tickets"}), {data: {key: "menu:native"}}) : null,
      ctx.host.can("ticket_form") ? button("Archive…", ask("ticket_form", {project_id: summary.project_id, task_id: summary.id, revision: summary.revision, form: "archive"}), {className: "danger", data: {key: "menu:archive"}}) : null,
    ].filter(Boolean)
    : [button("Copy key", () => { ctx.onToggleMenu?.(false); ctx.onCopyKey?.(stripBidi(summary.key)); }, {data: {key: "menu:copy-key"}})];
  return el("div", {className: "detail-overflow-menu", attrs: {role: "menu", "aria-label": "Ticket actions"}}, ...items);
}

/** Render the full shared Ticket detail (keeps `.ext-card` top-level when called without segment tabs for CL-757 tests). */
export function renderTicketDetail(detail, ctx = {}) {
  const {summary} = detail;
  const refs = detail.external_refs ?? summary.external_refs ?? [];
  const isOpen = !summary.archived && !["done", "canceled"].includes(displayCategory(summary));
  const externalCard = externalItemsCard(refs, {providers: detail.providers ?? ctx.providers, isOpen, cardKey: scopedKey(summary.project_id, summary.id)});
  const active = ctx.segment ?? "ticket";
  const counts = ticketSegmentCounts({notes: ctx.counts?.notes, files: ctx.counts?.files ?? summary.file_count, work: ctx.counts?.work});
  const segBar = ctx.onSegment ? renderDetailSegments({kind: "ticket", active, counts, onSelect: ctx.onSegment}) : null;
  const bodyNodes = renderActiveSegment(active, detail, externalCard, ctx);
  const panels = segBar ? ticketDetailSegments.map(seg => el("div", {
    className: "detail-tabpanel",
    attrs: {role: "tabpanel", id: `detail-panel-${seg.id}`, "aria-labelledby": `detail-panel-tab-${seg.id}`, ...(seg.id === active ? {tabindex: "0"} : {hidden: true})},
  }, ...(seg.id === active ? bodyNodes : []))) : bodyNodes;
  return [detailHeadBar(summary, ctx), overflowMenu(summary, ctx), factLine(summary, ctx, Boolean(externalCard)), nextStepBar(detail, ctx), segBar, ...panels].filter(Boolean);
}
