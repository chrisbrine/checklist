import {button, el, heading, note, paragraphs} from "./dom.js";
import {ago, exactTime} from "./workspace-agents-pieces.js";
import {scopedKey} from "./routes.js";
import {digestTitle} from "./workspace-overview-digest.js";
import {clipped, names, requestCount, work} from "./workspace-overview-model.js";

const label = (text, className = "ov-meta") => el("span", {className, text});
const action = (text, key, fn, name) => button(text, fn, {className: "link", data: {key}, attrs: {"aria-label": name}});
const list = rows => el("ul", {className: "ov-rows"}, ...rows.map(row => el("li", {data: {item: row.dataset.key}}, row)));
const keyed = (surface, row) => surface + scopedKey(row.project_id, row.id);
const readable = word => word?.replaceAll("_", " ").replace(/^./, c => c.toUpperCase());
const status = (text, tone) => label(text, "ov-state " + tone);
const projectName = (ctx, id) => ctx.projects?.get(id)?.name ?? "";

function section(key, title, count, tools, ...content) {
  const h = heading(2, title, "heading:" + key);
  h.id = "ov-" + key;
  return el("section", {data: {group: key, item: "group:" + key}, attrs: {"aria-labelledby": h.id}},
    el("div", {className: "ov-head"}, h, count != null && label(count), ...tools), ...content);
}

function showAll(ctx, key, page, rows) {
  if (!clipped(page, rows)) return null;
  return action(`Show all ${page.total}`, key, () => ctx.focus(key), `Show all ${page.total} · ${names[key]}`);
}

function requestRow(ctx, row) {
  const key = keyed("requests", row), current = key === ctx.selected;
  const project = projectName(ctx, row.project_id);
  const preview = el("button", {className: "ov-row ov-request", data: {key},
    attrs: {type: "button", "aria-expanded": String(current), "aria-current": current ? "true" : null},
    on: {click: () => ctx.preview(row, key)}},
  label([project, row.task_key].filter(Boolean).join(" · ")), label(row.title, "ov-title"),
  row.state === "snoozed" && status("Snoozed", "stale"));
  return el("div", {className: "ov-request-actions", data: {key: "row:" + key}}, preview,
    action("Respond", "open:" + key, () => ctx.inbox(row), "Respond in Needs You · " + row.title));
}

function requests(ctx, page) {
  if (!page) return section("requests", "Owner requests", null, [], note("Requests are unavailable."));
  const rows = page.rows.slice(0, 3);
  const open = (ctx.text || clipped(page, rows) || !rows.length) && action("Open Needs You", "inbox", () => ctx.inbox(null, ctx.text));
  const more = clipped(page, rows) && label(`Showing first ${rows.length}`);
  return section("requests", "Owner requests", requestCount(page), [more, open],
    rows.length > 0 && list(rows.map(row => requestRow(ctx, row))));
}

function projectRow(ctx, row) {
  return el("button", {className: "ov-row", attrs: {type: "button"}, data: {key: keyed("project", row)},
    on: {click: () => ctx.openProject(row.project_id)}},
  label(projectName(ctx, row.project_id) || "Project", "ov-title"), label(row.ticket_count, "ov-number"));
}

const stateByGroup = {
  needs_recovery: ["Needs recovery", "change"], needs_quiet: ["Quiet", "stale"], needs_active: ["Active", "accept"],
  needs_pickup: ["Ready", "accept"], needs_review: ["Review", "look"],
};

function ticketState(row, group) {
  if (group === "needs_recovery" && row.category === "blocked") return status("Blocked", "change");
  if (group === "recent_reviews") {
    const passed = ["pass", "passed", "approve"].includes(row.verdict);
    return status(passed ? "Passed" : readable(row.verdict), passed ? "accept" : "change");
  }
  return stateByGroup[group] ? status(...stateByGroup[group]) : null;
}

function when(instant) {
  if (!instant) return "";
  return new Date(instant).toLocaleString(undefined, {month: "short", day: "numeric", hour: "numeric", minute: "2-digit"});
}

function ticketDetail(row) {
  const attempt = row.attempt;
  const instant = attempt?.last_checkpoint;
  const elapsed = ago(instant);
  const detail = [attempt?.handler, attempt?.waiting_for_resource, when(row.created_at ?? row.completed_at)].filter(Boolean);
  if (!elapsed && !detail.length) return null;
  const text = detail.join(" · ");
  const time = elapsed && el("time", {data: {relativeTime: "1"}, attrs: {datetime: instant, title: exactTime(instant)}, text: "Last update " + elapsed});
  return el("span", {className: "ov-meta ov-detail", text: elapsed && text ? text + " · " : text}, time);
}

function ticketRow(ctx, row, group) {
  const project = projectName(ctx, row.project_id);
  return el("button", {className: "ov-row ov-ticket", data: {key: keyed(group, row)}, attrs: {type: "button"},
    on: {click: () => ctx.openTicket(row.project_id, row.task_id ?? row.id)}},
  label([project, row.key].filter(Boolean).join(" · ")), group !== "completed_since" && ticketState(row, group),
  label(row.title, "ov-title"), ticketDetail(row));
}

function counts(ctx, groups, keys, preview = []) {
  const allowed = keys.filter(key => groups[key] && groups[key].total !== "0");
  if (!allowed.length) return null;
  return el("div", {className: "ov-counts"}, ...allowed.map(key => {
    const page = groups[key], hidden = work.includes(key) && clipped(page, preview.filter(row => row.group === key));
    return el("button", {data: {key}, attrs: {type: "button"}, on: {click: () => ctx.focus(key)}},
      label(names[key], "ov-name"), label(page.total, "ov-number"), hidden && label("Show all", "ov-more"));
  }));
}

const clear = ctx => ctx.canClear && action("Clear", "clear", ctx.clear, "Clear completed tickets from this digest");

function projectsSection(ctx, groups, projects) {
  const page = groups.project_counts;
  if (!page || page.total === "0") return null;
  const preview = el("details", {className: "ov-projects", attrs: {open: ctx.showProjects},
    on: {toggle: event => { if (event.currentTarget.isConnected) ctx.showProjects = event.currentTarget.open; }}},
  el("summary", {data: {key: "project-preview"}, text: "Projects · " + page.total}),
  list(projects.map(row => projectRow(ctx, row))), showAll(ctx, "project_counts", page, projects));
  return el("section", {data: {group: "projects", item: "group:projects"}, attrs: {"aria-label": "Projects"}}, preview);
}

function workingSection(ctx, {groups, working}) {
  const health = counts(ctx, groups, work, working);
  const ready = counts(ctx, groups, ["needs_review", "needs_pickup"]);
  const agents = ctx.openAgents && action("Agents", "agents", ctx.openAgents);
  const idle = work.every(key => groups[key]?.total === "0");
  if (!health && !idle && !ready) return null;
  return section("working", "Working now", null, [agents], health,
    working.length ? list(working.map(row => ticketRow(ctx, row, row.group))) : idle && note("No work in progress."), ready);
}

function summary(ctx, model, requests) {
  const {groups, projects, results, completed} = model;
  return [
    workingSection(ctx, model), requests,
    groups.recent_reviews && groups.recent_reviews.total !== "0" && section("results", names.recent_reviews, null, [showAll(ctx, "recent_reviews", groups.recent_reviews, results)],
      results.length ? list(results.map(row => ticketRow(ctx, row, "recent_reviews"))) :
        note("These tickets are shown elsewhere on this page.")),
    groups.completed_since && groups.completed_since.total !== "0" && section("digest", digestTitle(ctx.visit), null, [showAll(ctx, "completed_since", groups.completed_since, completed), clear(ctx)],
      completed.length ? list(completed.map(row => ticketRow(ctx, row, "completed_since"))) : note("No new completions.")),
    projectsSection(ctx, groups, projects),
  ].filter(Boolean);
}

function pager(ctx, page) {
  if (!page.previous_cursor && !page.next_cursor) return null;
  return el("nav", {className: "ov-pager", attrs: {"aria-label": "Result pages"}},
    page.previous_cursor && button("Previous", () => ctx.page(page.previous_cursor), {data: {key: "previous"}}),
    page.next_cursor && button("Next", () => ctx.page(page.next_cursor), {data: {key: "next"}}));
}

function focused(ctx, page) {
  const key = ctx.group, title = key === "completed_since" ? digestTitle(ctx.visit) : names[key];
  const rows = page.rows.map(row => key === "project_counts" ? projectRow(ctx, row) : ticketRow(ctx, row, key));
  return section("focused", title, page.total, [action("Back", "back", ctx.back)],
    rows.length ? list(rows) : note("No matching items."), pager(ctx, page), clear(ctx));
}

function search(ctx, page) {
  if (!page) return section("matches", "Tickets", null, [], note("Tickets are unavailable."));
  const statuses = new Map();
  for (const row of page.rows) {
    const key = row.status_name;
    if (!statuses.has(key)) statuses.set(key, []);
    statuses.get(key).push(ticketRow(ctx, row, "match"));
  }
  const rows = [...statuses].flatMap(([name, tickets]) => [heading(3, name), list(tickets)]);
  return section("matches", "Tickets", `${page.total} matching`, [], ...(rows.length ? rows : [note("No matching tickets.")]), pager(ctx, page));
}

function overviewFailure(retry, key, message) {
  return el("div", {className: "ov-error"}, note(message), button("Retry", retry, {data: {key: "retry:" + key}}));
}

export function overviewView(ctx, parts) {
  if (!parts) return [];
  const nodes = overviewSections(ctx, parts);
  if (parts.stale) nodes.unshift(overviewFailure(ctx.retry, "stale", "Showing earlier information. Some updates couldn’t load."));
  return nodes;
}

function overviewSections(ctx, {overview, summary: result, group}) {
  const failure = key => overviewFailure(ctx.retry, key, "This list couldn’t load.");
  if (ctx.group) return [group ? focused(ctx, group) :
    section("focused", names[ctx.group], null, [action("Back", "back", ctx.back)], failure("group"))];
  if (!result && !overview) return [overviewFailure(ctx.retry, "summary", ctx.text ? "Search couldn’t load." : "Overview couldn’t load.")];
  const first = result ? requests(ctx, result.requests) : failure("summary");
  if (ctx.text) return result ? [first, search(ctx, result.tickets)] : [first];
  if (!overview) return [first, failure("overview")];
  return summary(ctx, overview, result?.requests?.total === "0" ? null : first);
}

export function requestPreview(ctx, row, {item, failed, loading}) {
  return [
    action("Back", "close", ctx.back),
    heading(2, item?.summary.title ?? row.title, "preview"),
    item ? status(readable(item.summary.status ?? row.state), "wait") : null,
    loading && note("Loading…"),
    failed && overviewFailure(ctx.retry, "request", item ? "Showing an earlier copy of this request." : "The request couldn’t load."),
    item && paragraphs(item.description || "No instructions."),
    item && action("Open Needs You", "open", () => ctx.inbox(row)),
  ];
}

export function projectSelect(projects, project, change) {
  const select = el("select", {attrs: {"aria-label": "Project"}, on: {change: event => change(event.target.value || null)}},
    el("option", {text: "All projects", attrs: {value: ""}}),
    ...[...projects].map(([id, row]) => el("option", {text: row.name, attrs: {value: id}})));
  select.value = project ?? "";
  return select;
}
