/* CL-864 T4: single note card with author, time, purpose, provenance, revisions and delivery disclosure.
 * Follows "Say each thing once": author and time once; purpose, reply state and delivery quietly behind the time.
 * Zero raw IDs or SHA-256 digests on the card; zero tooltips when hosted in the desktop app. */
import {purposeLabel} from "./detail-view.js";
import {button, disclosure, el, note} from "./dom.js";
import {formatStamp, plainText, renderDeliveryDisclosure} from "./note-delivery.js";
import {renderRichText} from "./rich-draw.js";

const extraPurposes = Object.freeze({update: "Status update", direction: "Owner direction"});
const nonAuthoritativePurposes = new Set(["decision", "action_required", "handoff"]);
const replyStateLabels = Object.freeze({
  pending: "Reply: pending",
  partially_answered: "Reply: partially answered",
  answered: "Reply: answered",
  addressed: "Reply: addressed",
  waived: "Reply: waived",
});

/** Human label for a structured note purpose; omits null/default "note". */
export function notePurposeLabel(purpose) {
  if (!purpose || purpose === "note") return null;
  if (Object.hasOwn(extraPurposes, purpose)) return extraPurposes[purpose];
  return plainText(purposeLabel(purpose));
}

/** Honest reply-state word; omits null or "none". */
export function noteReplyLabel(state) {
  if (!state || state === "none") return null;
  if (Object.hasOwn(replyStateLabels, state)) return replyStateLabels[state];
  return `Reply: ${plainText(state).replace(/_/g, " ")}`;
}

/** True when an agent note carries decision/handoff/action_required semantics and must mark non-authoritative provenance. */
export function isNonAuthoritativeAgentNote(origin, purpose) {
  return origin === "agent" && nonAuthoritativePurposes.has(purpose);
}

function renderParagraphs(text) {
  const parts = plainText(text).split(/\n{2,}/).filter(Boolean);
  if (!parts.length) return null;
  return el("div", {className: "note-body"}, ...parts.map(part => el("p", {text: part})));
}

function renderRelatedTickets(related, onOpenTicket) {
  if (!Array.isArray(related) || !related.length) return null;
  const items = related.map(ref => {
    const label = [plainText(ref.key), plainText(ref.title)].filter(Boolean).join(" · ");
    if (!label) return null;
    return el("li", {className: "note-related-item"}, onOpenTicket
      ? button(label, () => onOpenTicket(ref), {className: "link micro", data: {key: `note-ref:${ref.project_id}:${ref.id}`}})
      : el("span", {className: "micro quiet", text: label}));
  }).filter(Boolean);
  if (!items.length) return null;
  return el("div", {className: "note-related"},
    el("span", {className: "micro quiet", text: "Related"}),
    el("ul", {className: "note-related-list"}, ...items));
}

function renderNoteFiles(files, {host, fileHandles, onHandOut}) {
  if (!Array.isArray(files) || !files.length) return null;
  const items = files.map(file => {
    const name = plainText(file.name);
    const available = file.availability === "available";
    const handle = available && file.attachment_id ? fileHandles?.get?.(file.attachment_id) : null;
    const role = file.role ? plainText(file.role) : null;
    const status = available ? role : plainText(file.availability || "Unavailable");
    return el("li", {className: "note-file-row"},
      el("span", {className: "note-file-name small", text: name}),
      status ? el("span", {className: `micro ${available ? "quiet" : "change"}`, text: status}) : null,
      host?.can("hand_out") && handle
        ? button("Open…", () => onHandOut?.(handle), {className: "link micro", data: {key: `note-file:${file.attachment_id}`}})
        : null);
  });
  return el("ul", {className: "note-files", attrs: {"aria-label": "Note files"}}, ...items);
}

function renderRevisionItem(rev) {
  const kindWord = rev.kind === "retraction" ? "Retraction" : "Correction";
  const stamp = formatStamp(rev.created_at);
  return el("li", {className: "note-revision-item"},
    el("div", {className: "note-revision-head micro quiet"},
      el("span", {className: "note-revision-kind", text: kindWord}),
      rev.author ? el("span", {text: plainText(rev.author)}) : null,
      stamp ? el("time", {text: stamp, attrs: {datetime: rev.created_at}}) : null),
    renderParagraphs(rev.text));
}

function renderRevisions({messageId, revisionState, revisions, moreRevisions, expanded, onToggle}) {
  if (!revisionState && !(revisions?.length)) return null;
  const label = revisionState === "retracted" ? "Retracted · original retained" : "Corrected · original retained";
  return disclosure({
    label, key: `note-rev:${messageId}`, expanded: Boolean(expanded),
    onToggle: (_, next) => onToggle?.(messageId, next),
    content: () => [
      revisions?.length
        ? el("ul", {className: "note-revisions-list"}, ...revisions.map(renderRevisionItem))
        : note("Open full note to read revision history.", "small quiet"),
      moreRevisions ? note("More revisions are available.", "micro quiet") : null,
    ],
  });
}

function revisionWord(state) {
  if (state === "retracted") return "Retracted";
  return state === "corrected" ? "Corrected" : null;
}

const pick = (first, second, fallback = null) => (first !== undefined && first !== null ? first : (second ?? fallback));

// Revisions are append-only. Either read can see the retraction first.
function revisionState(row, detail) {
  if (row.revision_state === "retracted") return "retracted";
  return detail?.revision_state ?? row.revision_state ?? null;
}

export function noteDetailBehind(row, detail) {
  return revisionState(row, detail) !== (detail.revision_state ?? null);
}

function resolvedFields(row, detail) {
  const src = detail ?? {};
  return {
    author: plainText(pick(src.author, row.actor, "Unknown")),
    rawTime: pick(src.created_at, row.occurred_at, ""),
    origin: pick(src.origin, row.origin),
    purpose: pick(src.purpose, row.purpose),
    replyState: pick(row.expected_response_state, src.reply_state),
    revisionState: revisionState(row, detail),
    actionRequested: pick(src.action_requested, row.action_requested),
    isOwn: Boolean(pick(src.is_own, row.is_own, false)),
    bodyText: detail ? detail.text : (row.text_preview ?? ""),
    related: src.related?.length ? src.related : (row.related ?? []),
  };
}

function cardHeader({fields, deliveryTrigger}) {
  const stamp = formatStamp(fields.rawTime);
  const purposeText = notePurposeLabel(fields.purpose);
  const replyText = noteReplyLabel(fields.replyState);
  const revLabel = revisionWord(fields.revisionState);
  return el("div", {className: "note-card-head"},
    el("span", {className: "note-author", text: fields.author}),
    stamp ? el("time", {className: "note-time micro quiet", text: stamp, attrs: {datetime: fields.rawTime}}) : null,
    purposeText ? el("span", {className: `note-meta-word micro ${fields.purpose === "blocker" ? "change" : "quiet"}`, text: purposeText}) : null,
    replyText ? el("span", {className: "note-meta-word micro quiet", text: replyText}) : null,
    revLabel ? el("span", {className: "note-meta-word micro stale", text: revLabel}) : null,
    deliveryTrigger);
}

function fullNoteButton({messageId, row, detail, detailLoading, detailStale, detailError, onLoadDetail}) {
  if (!onLoadDetail) return null;
  const needsReload = detail && (detailStale || detailError || noteDetailBehind(row, detail));
  if (!needsReload && (detail || !(row.truncated || row.rich))) return null;
  return button(detailLoading ? "Loading…" : (needsReload ? "Reload note" : "Show full note"), () => onLoadDetail(row),
    {className: "link micro", data: {key: `note-full:${messageId}`}, attrs: {disabled: Boolean(detailLoading)}});
}

function desktopCardButtons({messageId, fields, ctx}) {
  const items = [];
  if (ctx.host?.can("note_correct") && fields.isOwn && fields.revisionState !== "retracted" && ctx.onCorrect) {
    items.push(button("Correct…", () => ctx.onCorrect(messageId), {className: "link micro", data: {key: `note-correct:${messageId}`}}));
  }
  if (ctx.host?.can("copy_text") && ctx.onCopySource) {
    items.push(button("Source", () => ctx.onCopySource(messageId), {className: "link micro", data: {key: `note-source:${messageId}`}}));
  }
  return items;
}

function cardActions({messageId, row, detail, fields, ctx}) {
  const items = [
    fullNoteButton({messageId, row, detail, detailLoading: ctx.detailLoading, detailStale: ctx.detailStale, detailError: ctx.detailError, onLoadDetail: ctx.onLoadDetail}),
    ...desktopCardButtons({messageId, fields, ctx}),
  ].filter(Boolean);
  return items.length ? el("div", {className: "note-card-actions"}, ...items) : null;
}

function noteSourceCopy(messageId, ctx) {
  if (ctx.host?.available) return ctx.host.can("copy_text") && ctx.onCopySource ? () => ctx.onCopySource(messageId) : null;
  return ctx.onCopyNoteText ? raw => ctx.onCopyNoteText(raw) : null;
}

function renderNoteBody(detail, fields, messageId, ctx) {
  if (!detail) {
    const body = renderParagraphs(fields.bodyText);
    const err = ctx.detailError ? note(plainText(ctx.detailError), "warning small") : null;
    return err ? el("div", {}, body, err) : body;
  }
  const unverified = detail.content_verified === false && Boolean(detail.content_json);
  const sourceKey = `source:note:${messageId}`;
  return el("div", {className: "note-body"},
    ctx.detailError ? note(plainText(ctx.detailError), "warning small") : null,
    unverified ? note("Rich view unavailable", "small quiet") : null,
    renderRichText(fields.bodyText, {
      baseHeadingLevel: 4, contentJson: unverified ? null : (detail.content_json ?? null),
      showSource: true, sourceKey, sourceOpen: Boolean(ctx.sourceOpen),
      onToggleSource: next => ctx.onToggleSource?.(sourceKey, next),
      onCopySource: noteSourceCopy(messageId, ctx),
      onCopyUrl: ctx.onCopyUrl, handles: ctx.handles ?? null,
      onOpenLink: ctx.onOpenLink ?? ctx.onHandOut, onOpenMedia: ctx.onOpenMedia ?? null,
      allowHtml: Boolean(ctx.host?.can?.("html_blocks")),
    }));
}

/** Render one note card from a History message row and optional loaded `NoteDetail`. */
export function renderNoteCard(row, ctx = {}) {
  const messageId = row.id;
  const detail = ctx.detail ?? null;
  const fields = resolvedFields(row, detail);
  const delivery = renderDeliveryDisclosure({
    messageId, deliveryState: row.delivery_state ?? null, expanded: Boolean(ctx.deliveryOpen),
    receipts: ctx.deliveryState ?? null, onToggle: ctx.onToggleDelivery,
    onMore: ctx.onMoreDeliveries, onRefresh: ctx.onRefreshDeliveries,
  });
  return el("li", {className: "note-card", data: {key: `note:${messageId}`, origin: fields.origin ?? ""}},
    cardHeader({fields, deliveryTrigger: delivery.trigger}),
    isNonAuthoritativeAgentNote(fields.origin, fields.purpose)
      ? el("p", {className: "note-provenance micro quiet", text: "Agent note (non-authoritative)"}) : null,
    fields.actionRequested ? el("p", {className: "note-action-req small", text: `Action requested: ${plainText(fields.actionRequested)}`}) : null,
    renderNoteBody(detail, fields, messageId, ctx),
    !detail && row.truncated ? el("p", {className: "micro quiet", text: "Preview truncated."}) : null,
    renderNoteFiles(detail?.files ?? [], {host: ctx.host, fileHandles: ctx.fileHandles, onHandOut: ctx.onHandOut}),
    renderRelatedTickets(fields.related, ctx.onOpenTicket),
    renderRevisions({
      messageId, revisionState: fields.revisionState,
      revisions: detail?.revisions ?? [], moreRevisions: Boolean(detail?.more_revisions),
      expanded: Boolean(ctx.revisionsOpen), onToggle: ctx.onToggleRevisions,
    }),
    delivery.panel,
    cardActions({messageId, row, detail, fields, ctx}));
}

export const noteCardModule = {ticket: "T4", ready: true};
