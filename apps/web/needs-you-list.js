/* The left side of the Needs You page: the two views, the search with its filters, the requests, and the tickets of the owner. */
import {button, el, note} from "./dom.js";
import {failureText} from "./loader.js";
import {scopedKey} from "./routes.js";
import {kindWords, purposeOf} from "./needs-you-model.js";
import {requestKey} from "./needs-you-reads.js";
import {textField} from "./needs-you-fields.js";
import {trouble} from "./needs-you-files.js";
import {blocks} from "./needs-you-request.js";
import {plain} from "./needs-you-text.js";
import {projectPick, timeMark, words} from "./workspace-agents-pieces.js";

const filters = [["open", "Open"], ["snoozed", "Snoozed"], ["answered", "Answered"], ["all", "All"]];
const countText = count => (count === null || count === undefined ? "" : BigInt(count).toLocaleString());

/** The number of a list that could not be read again would be an old one. The other list can be the one that is open, so the name says it. */
function segment(page, name, label, list, count) {
  const number = list.error ? el("b", {}, " –", el("span", {className: "visually-hidden", text: " could not be read"})) : count === null ? null : el("b", {text: ` ${countText(count)}`});
  return el("button", {attrs: {type: "button", "aria-pressed": String(page.segment === name)}, data: {key: `segment:${name}`}, on: {click: () => page.show(name)}}, el("span", {text: label}), number);
}

const segments = page => el("div", {className: "segments ask-segments", attrs: {role: "group", "aria-label": "View"}, data: {item: "segments"}},
  segment(page, "requests", "Requests", page.list, page.counts.open), segment(page, "tickets", "Your tickets", page.tickets, page.counts.tickets));

function searchField(page) {
  return textField("input", {className: "ask-search", attrs: {type: "search", placeholder: "Search", "aria-label": "Search requests", autocomplete: "off", spellcheck: "false"}, data: {key: "search"}, on: {input: event => page.search(event.currentTarget.value)}}, () => page.typed);
}

/** A filter names its count only when it is worth a press and the page does not say it already. */
function filterPill(page, [status, label]) {
  const count = status === "snoozed" && Number(page.counts.snoozed) ? page.counts.snoozed : null;
  return el("button", {className: "pill", attrs: {type: "button", "aria-pressed": String(page.filter.status === status)}, data: {key: `status:${status}`}, on: {click: () => page.setFilter({status})}},
    el("span", {text: label}), count ? el("b", {text: countText(count)}) : null);
}

export function toolbarNodes(page) {
  const projects = page.app.state.projects.map(project => ({...project, name: plain(project.name)}));
  if (page.segment === "tickets") return [segments(page)];
  const access = page.app.owner?.canWrite ? button("Devices and access", () => page.app.owner.admin("devices", page.filter.project),
    {className: "quiet-button", data: {item: "devices"}}) : null;
  return [segments(page), ...(access ? [access] : []), el("div", {className: "ask-filters", attrs: {role: "search"}, data: {item: "filters"}}, searchField(page),
    el("div", {className: "ask-pills", attrs: {role: "group", "aria-label": "State"}}, ...filters.map(filter => filterPill(page, filter))),
    projects.length > 1 ? projectPick(projects, page.filter.project, project => page.setFilter({project: project ?? ""})) : null)];
}

/** One request. Its name is heard in this order too: the title, then that it blocks work, then where it is. `kind` says that it is no question. */
function requestRow(row, page, kind) {
  const key = requestKey(row), isDraft = page.drafted.has(key), place = [kind, page.filter.project ? null : plain(page.app.projectName(row.project_id)), row.task_key].filter(Boolean).join(" · ");
  return el("li", {data: {item: key}}, el("button", {className: "ask-row", attrs: {type: "button", "aria-current": page.pane.key === key ? "true" : null}, data: {key}, on: {click: () => page.open(key)}},
    el("span", {className: "ask-title", text: row.title}), row.blocking && row.status === "open" ? blocks() : null,
    el("span", {className: "ask-meta"}, place ? el("span", {text: place}) : null, timeMark(row.created_at), isDraft ? el("span", {className: "ask-draft", text: "Draft"}) : null)));
}

/** The requests in the one order that every way through them has: the newest first, as the server gives them. The kind of a row is named only when there is more than one. */
function requestRows(rows, page) {
  const isMixed = new Set(rows.map(purposeOf)).size > 1;
  return el("ul", {className: "ask-rows"}, ...rows.map(row => requestRow(row, page, isMixed ? kindWords[purposeOf(row)] : null)));
}

function emptyRequests(page) {
  const {text, status} = page.filter, clear = () => page.search("", true);
  if (text) return el("div", {className: "ask-empty", data: {item: "empty"}}, note(`No request matches “${text}”.`), button("Clear search", clear, {data: {key: "search:clear"}}));
  const words = {open: "Nothing needs you.", snoozed: "No request is snoozed.", answered: "No request was answered yet.", all: "There is no request."};
  return el("div", {className: "ask-empty", data: {item: "empty"}}, note(words[status]));
}

/** The next page comes when its button nears the edge of the list. A press on it does the same. */
const moreButton = (page, list, label) => (list.next ? button(list.isLoading ? "Loading more…" : label, () => void page.more(), {className: "link ask-more", data: {key: "list:more"}}) : null);

function requestNodes(page) {
  const {list, host, filter} = page, sheet = name => () => host.ask("native_sheet", {sheet: name}).catch(() => {});
  const native = (name, label) => button(label, sheet(name), {className: "link ask-more", data: {key: `sheet:${name}`}});
  return [host.can("approval") && filter.status === "open" ? native("approval", "Approve a device or its access…") : null, list.rows.length ? requestRows(list.rows, page) : list.error ? null : emptyRequests(page),
    moreButton(page, list, "Show more requests"), host.can("media_receipts") && filter.status === "answered" ? native("media_receipts", "Media decisions saved on this computer…") : null];
}

function ticketRow(row, page) {
  const key = `ticket:${scopedKey(row.project_id, row.id)}`, state = row.status_name ?? words(row.status_category);
  return el("li", {data: {item: key}}, el("button", {className: "ask-row", attrs: {type: "button"}, data: {key}, on: {click: () => page.openTicket(row.project_id, row.id)}},
    el("span", {className: "ask-title", text: row.title}), el("span", {className: "ask-meta"}, el("span", {text: [row.key, state].filter(Boolean).join(" · ")}))));
}

const ticketNodes = page => (page.tickets.rows.length || page.tickets.error ? [el("ul", {className: "ask-rows"}, ...page.tickets.rows.map(row => ticketRow(row, page))), moreButton(page, page.tickets, "Show more tickets")]
  : [el("div", {className: "ask-empty", data: {item: "empty"}}, note("No ticket is assigned to you."))]);

/** The chosen list. A read that failed leaves the rows of before, and says so above them. */
export function listNodes(page) {
  const list = page.segment === "tickets" ? page.tickets : page.list, isEmpty = !list.rows.length;
  const problem = list.error ? trouble(isEmpty ? failureText(list.error, true) : "Not up to date", "list:retry", () => void page.retry()) : null;
  if (isEmpty && !list.isRead && !list.error) return [note("Loading…", "quiet ask-wait")];
  return [page.pane.row ? null : page.receipt.node(), problem, ...(page.segment === "tickets" ? ticketNodes(page) : requestNodes(page))];
}
