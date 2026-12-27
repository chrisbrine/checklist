/* Shared desktop-only bulk action bar (CL-864 T6: rows 64-66).
 * Zero browser bulk write authority: in a browser no bar or bulk command exists;
 * on desktop every press only asks `bulk_form` to open the native bulk sheet with NO preview and NO signature. */
import {button, el} from "./dom.js";
import {isIdentifier} from "./routes.js";
import {bulkMaxTickets} from "./ticket-intents.js";

/** Ordered bulk change buttons matching docs/server/shared-tickets-design.md#bulk-changes. */
export const bulkBarActions = Object.freeze([
  Object.freeze({change: "status", label: "Status…", defaultChoice: "Queue"}),
  Object.freeze({change: "tags", label: "Tags…", defaultChoice: null}),
  Object.freeze({change: "assignee", label: "Assignee…", defaultChoice: null}),
  Object.freeze({change: "epic", label: "Epic…", defaultChoice: null}),
  Object.freeze({change: "triage", label: "Triage…", defaultChoice: null}),
  Object.freeze({change: "archive", label: "Archive…", defaultChoice: "Archive"}),
]);

const validEditChanges = new Set(bulkBarActions.map(item => item.change));

/** True ONLY on a desktop host advertising `bulk_form`. Always false in a browser. */
export function canUseBulkBar(host) {
  return Boolean(host?.available && typeof host.can === "function" && host.can("bulk_form"));
}

/**
 * Normalize selected tickets into a single-project, <= 200-ticket bulk target list.
 * Carries displayed IDs only — never revisions, never command names, never signed values.
 */
export function resolveBulkSelection(items, preferredProjectId = null) {
  const list = Array.isArray(items) ? items : [];
  const clean = [];
  const seen = new Set();
  for (const item of list) {
    const project = item?.project_id;
    const id = item?.id;
    if (!isIdentifier(project) || !isIdentifier(id)) continue;
    const key = `${project}\0${id}`;
    if (seen.has(key)) continue;
    seen.add(key);
    clean.push({project_id: project, id});
  }
  const projectId = (preferredProjectId && isIdentifier(preferredProjectId) ? preferredProjectId : null) ?? clean[0]?.project_id ?? null;
  const sameProject = projectId ? clean.filter(item => item.project_id === projectId) : [];
  const ids = sameProject.slice(0, bulkMaxTickets).map(item => item.id);
  return {
    projectId,
    ids,
    totalSelected: clean.length,
    eligibleCount: ids.length,
    crossProject: clean.length > sameProject.length,
    capped: sameProject.length > bulkMaxTickets,
  };
}

/** Format the quiet selection count line (never shows raw IDs or hashes). */
export function bulkCountText(summary) {
  if (!summary?.totalSelected) return "0 selected";
  const base = `${summary.totalSelected} selected`;
  if (summary.crossProject) return `${base} · ${summary.eligibleCount} in one project`;
  if (summary.capped) return `${base} · first ${bulkMaxTickets} eligible`;
  return base;
}

/**
 * Open the native bulk sheet for `change` without running a preview or signing anything.
 * Refuses immediately when the host does not grant `bulk_form` (zero browser bulk authority).
 */
export function openBulkSheet(host, {projectId, taskIds = null, change}) {
  if (!canUseBulkBar(host)) {
    return Promise.reject(new Error("Bulk changes are only available in the Checklist desktop app."));
  }
  if (change === "undo" || change === "recover") {
    if (!isIdentifier(projectId)) return Promise.reject(new TypeError("Valid projectId required"));
    return host.ask("bulk_form", {project_id: projectId, change});
  }
  if (!validEditChanges.has(change)) return Promise.reject(new TypeError(`Unsupported bulk change: ${change}`));
  if (!isIdentifier(projectId)) return Promise.reject(new TypeError("Valid projectId required"));
  if (!Array.isArray(taskIds) || !taskIds.length || taskIds.length > bulkMaxTickets) {
    return Promise.reject(new RangeError(`Bulk changes require 1 to ${bulkMaxTickets} tickets`));
  }
  return host.ask("bulk_form", {project_id: projectId, task_ids: taskIds, change});
}

function renderRecoveryButton(host, projectId, {hasPending = false, hasUndo = false, onOpen}) {
  if (!projectId) return null;
  if (hasPending) {
    return button("Recover…", () => void Promise.resolve(onOpen ? onOpen("recover", null) : openBulkSheet(host, {projectId, change: "recover"})).catch(() => {}), {
      className: "quiet-button bulk-recovery", data: {key: "bulk:recover"},
    });
  }
  if (hasUndo) {
    return button("Undo…", () => void Promise.resolve(onOpen ? onOpen("undo", null) : openBulkSheet(host, {projectId, change: "undo"})).catch(() => {}), {
      className: "quiet-button bulk-undo", data: {key: "bulk:undo"},
    });
  }
  return null;
}

/**
 * Render the desktop bulk selection bar replacing the state pills while Select is active.
 * Returns null in a browser (zero dead controls and zero browser bulk authority).
 */
export function renderBulkBar(selectedItems, ctx = {}) {
  if (!canUseBulkBar(ctx.host)) return null;
  const summary = resolveBulkSelection(selectedItems, ctx.projectId ?? null);
  const canSubmit = summary.eligibleCount > 0 && Boolean(summary.projectId);
  const trigger = change => {
    if (!canSubmit) return;
    const run = ctx.onAction
      ? ctx.onAction(change, summary)
      : openBulkSheet(ctx.host, {projectId: summary.projectId, taskIds: summary.ids, change});
    void Promise.resolve(run).catch(() => {});
  };
  const recovery = renderRecoveryButton(ctx.host, summary.projectId ?? ctx.projectId ?? null, {
    hasPending: Boolean(ctx.hasPending), hasUndo: Boolean(ctx.hasUndo), onOpen: ctx.onAction,
  });
  return el("div", {
    className: "bulk-bar",
    attrs: {role: "toolbar", "aria-label": "Bulk ticket actions"},
    data: {count: String(summary.eligibleCount)},
  },
  el("div", {className: "bulk-selection-controls"},
    el("span", {className: "bulk-count", text: bulkCountText(summary)}),
    ctx.onSelectShown ? button("Select shown", () => ctx.onSelectShown(), {className: "quiet-button", data: {key: "bulk:select-shown"}}) : null,
    ctx.onClear ? button("Clear", () => ctx.onClear(), {className: "quiet-button", attrs: {disabled: summary.totalSelected === 0}, data: {key: "bulk:clear"}}) : null),
  el("div", {className: "bulk-actions"},
    ...bulkBarActions.map(item => button(item.label, () => trigger(item.change), {
      className: "bulk-action",
      attrs: {disabled: !canSubmit},
      data: {key: `bulk:${item.change}`},
    })),
    recovery),
  ctx.onExit ? button("✕", () => ctx.onExit(), {
    className: "icon bulk-close", attrs: {"aria-label": "Exit selection"}, data: {key: "bulk:exit"},
  }) : null);
}
