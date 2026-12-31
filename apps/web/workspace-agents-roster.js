/* The list of the Agents page: projects, their computers and the sessions there, each with its current work beside it. */
import {button, el, note} from "./dom.js";
import {failureText} from "./loader.js";
import {contactMark, counted, failed, fold, mark, words} from "./workspace-agents-pieces.js";
import {computerKey, sessionKey} from "./workspace-agents-reads.js";

/** So many pieces of work stand in a row. The session itself shows them all. */
const workShown = 2;
const currentLives = new Set(["current", "active", "quiet", "connected"]);
const doing = {
  implementer: {word: "Working", sign: "play", tone: "accept"},
  reviewer: {word: "Reviewing", sign: "look"},
  orchestrator: {word: "Orchestrating", sign: "people", tone: "leads"},
};

/** Silence alone never ends a session. Only the server says that one ended. */
export const isCurrent = agent => currentLives.has(agent.lifecycle);
export const workOf = agent => agent.work ?? [];

/** What a session does now, from its claims. A role that it states itself does not count here. */
export function stateOf(agent) {
  if (!isCurrent(agent)) return {word: words(agent.lifecycle) || "Ended", sign: "out"};
  const roles = workOf(agent).map(work => work.role), role = roles.find(name => name !== "orchestrator" && doing[name]) ?? roles.find(name => doing[name]);
  if (role) return doing[role];
  if (agent.activity === "quiet") return {word: "Quiet", sign: "pause", tone: "wait"};
  return {word: agent.activity === "active" ? "Active" : "Connected", sign: "wait", tone: "accept"};
}

export function roleText({role, stated_role: stated}) {
  return [role && words(role), stated && `stated: ${words(stated.role)}`].filter(Boolean).join(" · ");
}

function workLines(agent) {
  const work = workOf(agent), more = work.length - workShown;
  if (!work.length) return el("span", {className: "agent-work"});
  return el("span", {className: "agent-work"}, ...work.slice(0, workShown).map(item => el("span", {className: "work-line"}, el("span", {className: "key", text: item.key}), el("span", {className: "work-title", text: item.title}))),
    more > 0 ? el("span", {className: "micro quiet", text: `and ${more} more`}) : null);
}

/** Keep Message beside the session so the two actions have separate keyboard targets. */
function sessionRow(agent, page) {
  const key = sessionKey(agent), message = page.messageAction?.(agent);
  return el("li", {className: "agent-entry", data: {item: key}}, el("button", {
    className: "agent-row", attrs: {type: "button", "aria-current": page.isSelected(agent) ? "true" : null}, data: {key}, on: {click: () => page.open(key)},
  },
  el("span", {className: "agent-name"}, el("span", {className: "title", text: agent.label}), el("span", {className: "small agent-facts", text: [words(agent.provider), roleText(agent)].filter(Boolean).join(" · ")})),
  mark(stateOf(agent)), workLines(agent), contactMark(agent.last_contact)),
  message && button("Message", message, {className: "link agent-message", data: {key: "message:" + key},
    attrs: {"aria-label": "Message " + agent.label}}));
}

const sessionList = (agents, page) => el("ul", {className: "agent-rows"}, ...agents.map(agent => sessionRow(agent, page)));

/** A list that is read on its own: its rows, what failed, and the way to its next page. */
function readRows(list, key, page, rows, empty) {
  if (list.error) return [rows.length ? sessionList(rows, page) : null, failed(failureText(list.error), `${key}:retry`, () => page.readPart(key), list.isLoading)];
  if (!list.isRead) return [rows.length ? sessionList(rows, page) : null, note("Loading sessions…", "part-note")];
  return [rows.length ? sessionList(rows, page) : note(empty, "part-note"), list.next ? button("Show more sessions", () => page.morePart(key), {className: "link part-more", data: {key: `${key}:more`}}) : null];
}

/** Ended sessions stand apart from the current ones, and only when the reader asks for quiet agents too. */
function endedSessions(computer, page) {
  const key = `${computerKey(computer)}:ended`, list = page.parts.get(key);
  return fold({key, name: el("span", {text: "Ended sessions"}), isOpen: page.isOpen(key), onToggle: () => page.toggle(key), className: "fold-quiet",
    content: () => readRows(list, key, page, list.rows.filter(agent => !isCurrent(agent)), list.next ? "None among the sessions read so far." : "No session ended here.")});
}

function computerContent(computer, page) {
  const key = computerKey(computer), list = page.parts.get(key), given = computer.sessions ?? [], hidden = BigInt(computer.session_count) - BigInt(given.length);
  const all = button(`Show all ${counted(computer.session_count, "session")}`, () => page.readPart(key), {className: "link part-more", data: {key: `${key}:all`}});
  const wanted = (list?.rows ?? []).filter(agent => page.scope.isQuiet || agent.activity !== "quiet");
  const rows = list ? readRows(list, key, page, wanted.length ? wanted : given, "No sessions on this computer.") : [given.length ? sessionList(given, page) : null, hidden > 0n ? all : null];
  return [...rows, page.scope.isQuiet ? endedSessions(computer, page) : null];
}

/** The name of a computer. Sessions without a verified link to one stand under "Unknown computer". */
const computerName = computer => (computer.id === "unknown" ? "Unknown computer" : computer.label);

function computerPart(computer, page, level) {
  const key = computerKey(computer), isActive = page.hasWork && !page.scope.isQuiet;
  const count = isActive ? `${BigInt(computer.session_count).toLocaleString()} active` : counted(computer.session_count, "session");
  return el("li", {data: {item: key}}, fold({
    key, level, isOpen: page.isOpen(key), onToggle: () => page.toggle(key), content: () => computerContent(computer, page),
    name: [el("span", {className: "computer-name", text: computerName(computer)}), el("span", {className: "tally", text: count})],
  }));
}

function byProject(rows) {
  const projects = new Map();
  for (const computer of rows) projects.set(computer.project_id, [...(projects.get(computer.project_id) ?? []), computer]);
  return [...projects];
}

function emptyRoster(page) {
  if (page.scope.isQuiet) return el("div", {className: "empty"}, note("No agent is connected here."));
  return el("div", {className: "empty"}, note("No agent is active now."), button("Show quiet agents", () => page.setQuiet(true), {data: {key: "empty:quiet"}}));
}

/** A project by its name, which leads to its tickets where the page can open them. */
function projectHead(project, {app, ports}) {
  const name = app.projectName(project);
  return el("h2", {attrs: {tabindex: -1}}, ports.openProject ? button(name, () => ports.openProject(project), {className: "link", data: {key: `tickets:${project}`}}) : name);
}

const rosterFailed = (page, text) => failed(text, "roster:retry", () => void page.retry(), page.list.isLoading);

/** What stands in the place of the rows: why there are none, or that they are still read. */
function withoutRows(page) {
  const {list, notice} = page, text = list.error ? failureText(list.error, true) : notice;
  if (text) return rosterFailed(page, text);
  return list.isRead ? emptyRoster(page) : note("Loading agents…", "part-note");
}

/** The whole list. When one project is chosen, its name stands in the choice above and is not repeated. */
export function rosterNodes(page) {
  const {list, scope, notice} = page;
  if (!list.rows.length) return [withoutRows(page)];
  // Old rows stay after a failure, with the word that they are old. The live updates try again too.
  const trouble = list.error ? rosterFailed(page, failureText(list.error, true, "shown")) : null;
  const parts = byProject(list.rows).map(([project, computers]) => el("section", {className: "agent-project", attrs: {"aria-label": scope.project ? page.app.projectName(project) : null}, data: {item: `project:${project}`}},
    scope.project ? null : projectHead(project, page),
    el("ul", {className: "sheet"}, ...computers.map(computer => computerPart(computer, page, scope.project ? 2 : 3)))));
  return [trouble, notice ? note(notice, "part-note") : null, ...parts, list.next ? button(list.isLoading ? "Loading more…" : "Show more computers", () => page.more(), {className: "page-more", data: {key: "roster:more"}}) : null];
}
