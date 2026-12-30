import {reviewPanel} from "./review-panel.js";
/* Shared Work panel (CL-864 T7: rows 139-156), registering into T0's `detailSegments` for `ticket:work`.
 * Orchestrates health/attempts, submissions/sources, reviews/findings, and conversations/handoffs with strict secret scrubbing. */
import {renderAttemptsSection} from "./attempts-view.js";
import {plainText, renderConversationsSection, scrubWorkPayload, secretFieldNames} from "./conversations-view.js";
import {detailSegments} from "./detail-segments.js";
import {button, el, note} from "./dom.js";
import {renderReviewsSection} from "./review-view.js";
import {paths} from "./routes.js";
import {renderSubmissionsSection} from "./submission-view.js";
import {ticketReads} from "./ticket-routes.js";

/** Deep-check whether any forbidden credential field name or canary token appears in a string or object tree. */
export function containsWorkSecret(value, canaries = [], depth = 0) {
  if (depth > 16 || value === null || value === undefined) return false;
  if (typeof value === "string") return canaries.some(token => token && value.includes(token));
  if (typeof value !== "object") return false;
  if (Array.isArray(value)) return value.some(item => containsWorkSecret(item, canaries, depth + 1));
  return Object.entries(value).some(([k, entry]) => secretFieldNames.has(k.toLowerCase()) || containsWorkSecret(entry, canaries, depth + 1));
}

function pickSubmissionId(rows, selectedSubmissionId) {
  if (selectedSubmissionId && rows.some(r => r.id === selectedSubmissionId)) return selectedSubmissionId;
  return rows.find(r => r.is_current)?.id ?? rows[0]?.id ?? null;
}

const emptyPage = {rows: [], next: null};

/** Lazily load all T7 Work reads (`health`, `attempts`, `submissions`, `submissionDetail`, `review`, `sources`), tolerating 400/404. */
export class WorkPanelLoader {
  #reader;

  constructor(reader) {
    this.#reader = reader;
  }

  async #safeRead(path, decoder, scope, signal) {
    try {
      const reply = await this.#reader.json(path, decoder, scope, signal);
      return scrubWorkPayload(reply?.data ?? null);
    } catch (error) {
      if (error?.name === "AbortError") throw error;
      if (error?.status === 400 || error?.status === 404) return null;
      throw error;
    }
  }

  async load(projectId, taskId, {selectedSubmissionId = null, signal = null} = {}) {
    const scope = {project_id: projectId, parent_id: taskId};
    const [healthWrap, attempts, submissions, review, sources] = await Promise.all([
      this.#safeRead(ticketReads.ticketHealth(projectId, taskId), "decodeTicketHealth", scope, signal),
      this.#safeRead(paths.section(projectId, taskId, "attempts", null), "decodeTicketAttempts", scope, signal),
      this.#safeRead(ticketReads.submissions(projectId, taskId), "decodeSubmissions", scope, signal),
      this.#safeRead(paths.section(projectId, taskId, "review", null), "decodeTicketReview", scope, signal),
      this.#safeRead(ticketReads.ticketSources(projectId, taskId), "decodeTicketSources", scope, signal),
    ]);
    const chosenId = pickSubmissionId(submissions?.rows ?? [], selectedSubmissionId);
    const submission = chosenId ? await this.selectSubmission(projectId, taskId, chosenId, {signal}) : null;
    return {
      health: healthWrap?.item ?? null,
      attempts: attempts ?? emptyPage,
      submissions: submissions ?? emptyPage,
      selectedSubmissionId: chosenId,
      submission,
      review: review ?? emptyPage,
      sources: sources ?? emptyPage,
    };
  }

  async selectSubmission(projectId, taskId, submissionId, {signal = null} = {}) {
    const scope = {project_id: projectId, parent_id: taskId, object_id: submissionId};
    const wrap = await this.#safeRead(ticketReads.submissionDetail(projectId, taskId, submissionId), "decodeSubmissionDetail", scope, signal);
    return wrap?.item ?? null;
  }
}

function pageSource(direct, map, key) {
  const source = direct ?? map?.get?.(key);
  if (!source) return emptyPage;
  return {rows: source.rows ?? [], next: source.next ?? source.next_cursor ?? null};
}

function hasOwnerReviewClaim(detail, attempts) {
  const holder = detail?.step?.holder;
  if (holder?.is_owner && holder?.phase === "review") return true;
  return attempts.rows.some(r => r.is_owner && r.phase === "review" && r.state === "active");
}

function optionalPage(value) {
  return value ? pageSource(value, null, null) : null;
}

function normalizeWorkInputs(ctx) {
  const detail = scrubWorkPayload(ctx.detail ?? null);
  const summary = detail?.summary;
  const attempts = pageSource(ctx.attempts, ctx.state, "attempts");
  return {
    detail,
    projectId: ctx.projectId ?? summary?.project_id ?? null,
    taskId: ctx.taskId ?? summary?.id ?? null,
    health: scrubWorkPayload(ctx.health ?? null),
    attempts,
    review: pageSource(ctx.review, ctx.state, "review"),
    submissions: optionalPage(ctx.submissions),
    submission: scrubWorkPayload(ctx.submission ?? null),
    sources: optionalPage(ctx.sources),
    expanded: ctx.expanded instanceof Set ? ctx.expanded : new Set(),
    host: ctx.host ?? null,
    ownerReviewClaim: hasOwnerReviewClaim(detail, attempts),
  };
}

function moreHandler(specific, fallback, section) {
  if (specific) return specific;
  return fallback ? () => fallback(section) : null;
}

/** Render the full shared Work panel (health, submissions, attempts, reviews, conversations, sources). */
export function renderWorkPanel(ctx = {}) {
  const data = normalizeWorkInputs(ctx);
  const browserNotice = data.host?.available
    ? null
    : note("Everything else is changed in the Checklist desktop app.", "micro quiet work-browser-hint");
  return el("div", {className: "work-panel", data: {ticket: plainText(data.taskId ?? "")}},
    data.host?.owner?.active ? button("Work and review actions…", () => void data.host.ask("work_form", {
      project_id: data.projectId, task_id: data.taskId, form: "start",
    })) : null,
    ...[ctx.attempts, ctx.review, ctx.health, ctx.sources].filter(page => page?.error).map(page => note(page.error, "warning")),
    renderAttemptsSection({
      detail: data.detail, health: data.health, attempts: data.attempts, host: data.host,
      now: ctx.now ?? Date.now(), expanded: data.expanded, onToggle: ctx.onToggle, onAsk: ctx.onAsk,
      onMore: moreHandler(ctx.onMoreAttempts, ctx.onMore, "attempts"),
    }),
    renderSubmissionsSection({
      projectId: data.projectId, taskId: data.taskId, submissions: data.submissions, submission: data.submission,
      selectedSubmissionId: ctx.selectedSubmissionId ?? null, sources: data.sources, host: data.host,
      handles: ctx.fileHandles ?? ctx.handles ?? null, expanded: data.expanded, onToggle: ctx.onToggle,
      state: ctx.submissions, onRetry: ctx.onRetryWork, onMore: ctx.onMoreWork,
      fileAction: ctx.submissionFileAction, onSelectSubmission: ctx.onSelectSubmission, onInspectFile: ctx.onInspectSubmissionFile ?? ctx.onInspectFile,
      onAsk: ctx.onAsk, onMoreSources: ctx.onMoreSources,
    }),
    renderReviewsSection({
      detail: data.detail, review: data.review, host: data.host, ownerReviewClaim: data.ownerReviewClaim,
      expanded: data.expanded, onToggle: ctx.onToggle, onAsk: ctx.onAsk,
      onMore: moreHandler(ctx.onMoreReview, ctx.onMore, "review"), onOpenRequest: ctx.onOpenRequest,
    }),
    reviewPanel(data, ctx.onSelectSubmission),
    renderConversationsSection({
      projectId: data.projectId, taskId: data.taskId, conversations: data.health?.conversations ?? ctx.conversations ?? [],
      host: data.host, canCodexDraft: Boolean(ctx.canCodexDraft), onAsk: ctx.onAsk,
    }),
    browserNotice);
}

/** Register the T7 Work panel into T0's `DetailSegmentRegistry` automatically on import. */
detailSegments.register("ticket", "work", ctx => renderWorkPanel(ctx));
