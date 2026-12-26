import {isIdentifier, scopedKey} from "./routes.js";

export const work = ["needs_recovery", "needs_quiet", "needs_active"];
export const names = {
  needs_recovery: "Recovery", needs_quiet: "Quiet", needs_active: "Active",
  needs_review: "Ready for review", needs_pickup: "Ready for pickup",
  project_counts: "Projects", recent_reviews: "Latest results", completed_since: "Completed",
};
const limits = {project_counts: 20, recent_reviews: 12, completed_since: 20};
export const ticketKey = row => scopedKey(row.project_id, row.task_id ?? row.id);
const count = value => typeof value === "string" && /^(0|[1-9]\d{0,18})$/.test(value);
const validCursor = value => value == null || (typeof value === "string" && /^[\w-]{1,4096}$/.test(value));

function check(ok) {
  if (!ok) throw new Error("Unexpected Overview response");
}

function checkRows(rows, total, limit, projects) {
  check(count(total) && rows.length <= limit && BigInt(total) >= rows.length);
  const seen = new Set();
  for (const row of rows) {
    const key = scopedKey(row.project_id, row.id);
    check(projects.has(row.project_id) && isIdentifier(row.id) && !seen.has(key));
    seen.add(key);
  }
}

function checkPaging(page) {
  check(validCursor(page.next_cursor) && validCursor(page.previous_cursor));
  check(page.has_more === Boolean(page.next_cursor));
}

/** Only accept decoded rows in the current grant set, including rows outside the preview. */
export function groupPage(page, surface, projects, preview = false) {
  if (!preview) check(page.workspace_version === 1 && page.surface === surface);
  checkPaging(page);
  checkRows(page.rows, page.total, preview ? limits[surface] ?? 5 : 50, projects);
  if (surface === "project_counts") {
    for (const row of page.rows) check(row.project_id === row.id && count(row.ticket_count));
  }
  if (surface === "recent_reviews") {
    for (const row of page.rows) check(isIdentifier(row.task_id));
  }
  return page;
}

export function summaryPage(data, projects, counts = {}) {
  check(data.schema_version === 1);
  const {tickets_page: page} = data;
  const requests = page.requests_available, tickets = page.tickets_available;
  check(typeof requests === "boolean" && typeof tickets === "boolean" && (requests || tickets));
  if (requests) checkRows(page.overview_requests, page.overview_request_count, 50, projects);
  if (tickets) {
    checkRows(page.tasks, page.matched_count, 50, projects);
    checkPaging(page);
  }
  const supplied = page.overview_snoozed_count != null || page.overview_actionable_count != null;
  return {
    requests: requests ? {rows: page.overview_requests, total: page.overview_request_count,
      snoozed: supplied ? page.overview_snoozed_count : counts.snoozed,
      actionable: supplied ? page.overview_actionable_count : counts.actionable} : null,
    tickets: tickets ? {rows: page.tasks, total: page.matched_count, next_cursor: page.next_cursor,
      previous_cursor: page.previous_cursor, has_more: page.has_more} : null,
  };
}

function unique(rows, seen, limit) {
  const results = [];
  for (const row of rows) {
    const key = ticketKey(row);
    if (seen.has(key)) continue;
    seen.add(key);
    results.push(row);
    if (results.length === limit) break;
  }
  return results;
}

function workingRows(groups) {
  const rows = work.flatMap(group => (groups[group]?.rows ?? []).map(row => ({...row, group})));
  const choices = unique(rows, new Set(), rows.length);
  const active = choices.find(row => row.group === "needs_active");
  const preview = choices.slice(0, 3);
  if (active && !preview.includes(active)) preview[2] = active;
  return preview;
}

function topProjects(rows, projects) {
  const byName = new Intl.Collator("en", {numeric: true});
  return [...rows].sort((a, b) => {
    const difference = BigInt(b.ticket_count) - BigInt(a.ticket_count);
    if (difference) return difference > 0n ? 1 : -1;
    const left = projects.get(a.project_id), right = projects.get(b.project_id);
    return byName.compare(left.name, right.name) || left.order - right.order;
  }).slice(0, 5);
}

export function clipped(page, visible) {
  return page.has_more || page.total !== String(visible.length);
}

/** Deduplicate previews only. Keep completions ahead of verdicts so a passing review never delays the digest. */
export function overviewRows(data, projects) {
  check(data.schema_version === 1 && data.workspace_version === 1 && data.surface === "overview");
  const groups = {};
  for (const key of Object.keys(names)) {
    const page = data.groups[key];
    if (page != null && page.available !== false) groups[key] = groupPage(page, key, projects, true);
  }
  const working = workingRows(groups);
  const seen = new Set(working.map(ticketKey));
  const completed = unique(groups.completed_since?.rows ?? [], seen, 3);
  const results = unique(groups.recent_reviews?.rows ?? [], seen, 3);
  return {groups, working, completed, results, projects: topProjects(groups.project_counts?.rows ?? [], projects)};
}

/** The request state stays open while snoozed. Use only exact counts for this query and scope. */
export function requestCount({total, snoozed, actionable}, supplied = snoozed) {
  if (total === "0") return "0";
  if (!count(supplied) && count(actionable) && BigInt(actionable) <= BigInt(total)) {
    supplied = String(BigInt(total) - BigInt(actionable));
  }
  if (!count(supplied) || BigInt(supplied) > BigInt(total)) return `${total} total · includes snoozed`;
  return supplied === "0" ? `${total} total` : `${total} total · ${supplied} snoozed`;
}
