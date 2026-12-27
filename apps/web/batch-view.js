/* Shared read-only review batch detail view: phase, dates, paged members with verdicts, outcome and folded Details (CL-864 T6: row 105). */
import {badge, button, disclosure, el, facts, note} from "./dom.js";
import {displayCategory} from "./ticket-groups.js";
import {cleanText, formatDate, parseCount} from "./epics-view.js";
import {ticketStateMark} from "./glyphs.js";
import {scopedKey} from "./routes.js";
import {ticketReads} from "./ticket-routes.js";

const verdictTones = Object.freeze({
  pass: "ready",
  passed: "ready",
  fail: "blocked",
  failed: "blocked",
  waived: "parked",
  inconclusive: "review",
});

/** Build the read path for a batch detail or its next members page (`?members=<cursor>`). */
export function batchDetailPath(projectId, batchId, membersCursor = null) {
  return ticketReads.batchDetail(projectId, batchId, membersCursor);
}

/** Merge a newly fetched `BatchDetail` member page without duplicating member entries. */
export function appendBatchMembers(existing, nextPage) {
  const base = existing?.members ?? [];
  const added = nextPage?.members ?? [];
  const seen = new Set(base.map(m => m.ticket?.id ?? "").filter(Boolean));
  const merged = [...base, ...added.filter(m => {
    const id = m.ticket?.id ?? "";
    if (!id) return true;
    if (seen.has(id)) return false;
    seen.add(id);
    return true;
  })];
  return {...(nextPage ?? existing), summary: nextPage?.summary ?? existing?.summary, members: merged, more_members: nextPage?.more_members ?? null};
}

function renderReasonCard(title, reason) {
  if (!reason?.text) return null;
  const meta = [cleanText(reason.actor || ""), formatDate(reason.at)].filter(Boolean).join(" · ");
  return el("div", {className: "record batch-outcome-card"},
    el("div", {className: "record-head"},
      el("span", {className: "record-title", text: title}),
      meta ? el("span", {className: "micro quiet", text: meta}) : null),
    el("p", {className: "small", text: cleanText(reason.text)}));
}

function renderMemberRow(member, onOpenTicket) {
  const ticket = member.ticket;
  const heading = ticket
    ? el("button", {
      className: "link batch-member-link",
      attrs: {type: "button"},
      data: {key: `batch-member:${scopedKey(ticket.project_id, ticket.id)}`},
      on: {click: event => onOpenTicket?.(ticket, event.currentTarget)},
    }, el("span", {className: "key", text: cleanText(ticket.key)}), el("span", {text: ` ${cleanText(ticket.title)}`}))
    : el("span", {className: "record-title", text: "Unavailable ticket"});
  const verdict = cleanText(member.verdict || "");
  const stateWord = cleanText((member.state || "").replaceAll("_", " "));
  return el("li", {className: "record batch-member-row"},
    el("div", {className: "record-head"},
      heading,
      ticket ? ticketStateMark(displayCategory(ticket), cleanText(ticket.status_name)) : null,
      verdict ? badge(`Verdict: ${verdict}`, verdictTones[verdict.toLowerCase()] ?? "neutral") : null,
      stateWord ? badge(stateWord, "neutral") : null),
    member.reason ? el("p", {className: "small quiet", text: cleanText(member.reason)}) : null);
}

function renderDates(summary) {
  const pairs = [
    ["Phase", cleanText(summary?.phase)],
    ["State", cleanText(summary?.state)],
    ["Members", String(parseCount(summary?.member_count) ?? 0)],
    ["Created", formatDate(summary?.created_at)],
    ["Submitted", formatDate(summary?.submitted_at)],
    ["Finished", formatDate(summary?.finished_at)],
  ];
  return facts(pairs);
}

function renderBatchFacts(detail, ctx) {
  const list = Array.isArray(detail?.facts) ? detail.facts : [];
  const pairs = list.map(fact => [cleanText(fact.name), cleanText(fact.value)]).filter(([name, value]) => name && value);
  if (!pairs.length) return null;
  return disclosure({
    label: "Details",
    key: "batch:details",
    expanded: Boolean(ctx.detailsOpen),
    onToggle: (_key, next) => ctx.onToggleDetails?.(next),
    content: () => [facts(pairs)],
  });
}

function renderBatchHead(summary, ctx) {
  const titleText = cleanText(summary.name) || "Review batch";
  const tone = summary.state === "completed" ? "done" : "review";
  return el("header", {className: "group-detail-head"},
    el("div", {className: "group-head-top"},
      ctx.onBack ? button("← Triage", () => ctx.onBack(), {className: "quiet-button", data: {key: "batch:back"}}) : null,
      badge(cleanText(summary.state || "open"), tone),
      el("span", {className: "micro quiet", text: "Read only"}),
      ctx.onClose ? button("✕", () => ctx.onClose(), {className: "icon", attrs: {"aria-label": "Close details"}, data: {key: "batch:close"}}) : null),
    el("h2", {className: "group-detail-title", text: titleText, attrs: {tabindex: -1}}));
}

function renderBatchMembersSection(detail, ctx) {
  const members = Array.isArray(detail?.members) ? detail.members : [];
  const memberList = members.length
    ? el("ul", {className: "records"}, ...members.map(member => renderMemberRow(member, ctx.onOpenTicket)))
    : note("No members recorded in this batch.", "hint");
  const moreMembers = detail?.more_members
    ? el("div", {className: "pager"},
      button(ctx.loadingMore ? "Loading…" : "Load more members", () => ctx.onMoreMembers?.(detail.more_members), {
        attrs: {disabled: Boolean(ctx.loadingMore)}, data: {key: "batch:more-members"},
      }))
    : null;
  return el("section", {className: "group-section"}, el("h3", {text: "Members"}), memberList, moreMembers);
}

/**
 * Render the strictly read-only Batch detail view (row 105).
 * No write actions are drawn; digests, revisions and batch IDs stay folded under Details.
 */
export function renderBatchDetail(detail, ctx = {}) {
  const summary = detail?.summary ?? {};
  const titleText = cleanText(summary.name) || "Review batch";
  const outcomes = [
    detail?.reason ? el("p", {className: "small", text: cleanText(detail.reason)}) : null,
    renderReasonCard("Dispatch", detail?.dispatch),
    renderReasonCard("Outcome", detail?.disposition),
  ].filter(Boolean);
  return el("article", {className: "group-detail batch-detail", attrs: {role: "region", "aria-label": titleText}},
    renderBatchHead(summary, ctx),
    renderDates(summary),
    outcomes.length ? el("section", {className: "group-section"}, el("h3", {text: "Outcome"}), ...outcomes) : null,
    renderBatchMembersSection(detail, ctx),
    renderBatchFacts(detail, ctx));
}
