/* The timeline of the Activity page: what happened, newest first, by day. The reason of an event stands with it, so that nothing has to be opened to read it. */
import {button, el, note} from "./dom.js";
import {failureText} from "./loader.js";
import {scopedKey} from "./routes.js";
import {dayName, failed, projectPick, timeMark, toggle, words} from "./workspace-agents-pieces.js";

/** One event. Only what the server names as a destination is a link, and the project only when the reader may open it. */
function eventRow(row, page) {
  const {app, ports, scope, isExact} = page, key = `event:${scopedKey(row.project_id, row.id)}`, kind = words(row.kind), name = app.projectName(row.project_id), reason = row.data?.reason?.trim();
  const project = ports.openProject ? button(name, () => ports.openProject(row.project_id), {className: "link", data: {key: `${key}:project`}}) : el("span", {text: name});
  const ticket = row.task_id && ports.openTicket ? button("Open ticket", () => ports.openTicket(row.project_id, row.task_id), {className: "link", attrs: {"aria-label": `Open ticket: ${kind}, ${name}`}, data: {key: `${key}:ticket:${row.task_id}`}}) : null;
  const links = [scope.project ? null : project, ticket].filter(Boolean);
  return el("li", {className: "event", data: {item: key}},
    el("span", {className: "title", text: kind}), links.length ? el("span", {className: "event-links"}, ...links) : null, timeMark(row.created_at, isExact),
    reason ? el("p", {className: "event-reason", text: reason}) : null);
}

/** The rows by day, in the order of the server. */
function days(rows) {
  const groups = [];
  for (const row of rows) {
    const name = dayName(row.created_at);
    if (groups.at(-1)?.name !== name) groups.push({name, rows: []});
    groups.at(-1).rows.push(row);
  }
  return groups;
}

/** How many events match, and how their times are written. */
function countLine(page) {
  const {data, isExact, isSearching} = page;
  const text = isSearching ? "Searching…" : `${BigInt(data.total).toLocaleString()} matching`;
  return el("div", {className: "count-line", data: {item: "count"}}, el("p", {className: "tally", text, attrs: {tabindex: -1}, data: {key: "count"}}), toggle("times:exact", "Exact times", isExact, () => page.setExact(!page.isExact)));
}

/** Both directions stay in their places, also at the ends, so that a second press never hits another button. */
function pager(page) {
  const {data} = page;
  if (!data.next_cursor && !data.previous_cursor) return null;
  // The cursor is looked up when the button is pressed: the button stays while its page changes.
  const step = (name, cursor, key) => button(name, () => { if (page.data?.[key]) void page.move(page.data[key]); }, {attrs: {"aria-disabled": cursor ? null : "true"}, data: {key: `page:${key}`}});
  return el("nav", {className: "page-steps", attrs: {"aria-label": "Pages"}, data: {item: "steps"}}, step("Previous", data.previous_cursor, "previous_cursor"), step("Next", data.next_cursor, "next_cursor"));
}

const newer = page => el("div", {className: "notice newer", data: {item: "newer"}}, el("span", {text: "There is newer activity."}), button("Show latest", () => page.showLatest(), {data: {key: "latest"}}));

export function timelineNodes(page) {
  const {data, error, scope} = page, trouble = error ? failed(failureText(error, true, data && page.isRetried ? "shown" : null), "activity:retry", () => void page.retry(), page.isTrying) : null;
  if (!data) return [trouble ?? note("Loading activity…", "part-note")];
  const groups = days(data.rows).map(({name, rows}) => el("section", {data: {item: `day:${name}`}}, el("h2", {text: name, attrs: {tabindex: -1}}), el("ol", {className: "sheet"}, ...rows.map(row => eventRow(row, page)))));
  const empty = el("div", {className: "empty"}, note(scope.text ? "Nothing matches this search." : "Nothing happened here yet."));
  return [page.hasNewer ? newer(page) : null, trouble, countLine(page), ...(groups.length ? groups : [empty]), pager(page)];
}

/** The project and the search. The search looks at the kind of an event and at its reason. */
export function activityBar(page) {
  const input = el("input", {attrs: {type: "search", placeholder: "Search events and reasons", "aria-label": "Search events and reasons", autocomplete: "off", spellcheck: "false", enterkeyhint: "search"}, data: {key: "activity:search"},
    on: {input: event => page.type(event.currentTarget.value), keydown: event => { if (event.key === "Enter") void page.search(); }}});
  input.value = page.typed;
  return el("div", {className: "scope-bar", attrs: {role: "search"}, data: {item: "scope"}}, projectPick(page.app.state.projects, page.scope.project, project => void page.setProject(project)), input);
}
