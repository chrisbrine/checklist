/* The notes that a session received, by ticket. One press shows the exact text of a note. Reading one never acknowledges it, and nothing here writes. */
import {ownerAllowed} from "./owner-actions.js";
import {sendToSession} from "./agents-session-actions.js";
import {button, el, facts, note} from "./dom.js";
import {purposeLabel} from "./detail-view.js";
import {failureText} from "./loader.js";
import {scopedKey} from "./routes.js";
import {counted, deliveryOf, exactTime, failed, fold, mark, timeMark, words} from "./workspace-agents-pieces.js";
import {isGone} from "./workspace-agents-reads.js";
import {isCurrent, workOf} from "./workspace-agents-roster.js";

const closedStates = new Set(["done", "completed", "canceled", "cancelled"]);
const origins = {human_ui: "The owner, verified", agent: "An agent", system: "Checklist"};

/** The notes by project and ticket, in the order of the server. Tickets come before the notes without one, and closed tickets stand apart until they are opened again. */
export function noteGroups(rows, agent) {
  const groups = new Map(), known = new Map(workOf(agent).filter(work => work.kind === "ticket").map(work => [scopedKey(work.project_id, work.id), work]));
  for (const row of rows) {
    const key = scopedKey(row.project_id, row.task_id), work = known.get(key);
    const group = groups.get(key) ?? {key, project: row.project_id, ticket: row.task_id, name: row.task_key ?? work?.key ?? null, title: row.task_title ?? work?.title ?? null,
      state: row.status_category ?? (work ? "active" : null), rows: []};
    group.rows.push(row);
    groups.set(key, group);
  }
  const all = [...groups.values()], isClosed = group => closedStates.has(group.state), open = all.filter(group => !isClosed(group));
  return {open: [...open.filter(group => group.ticket), ...open.filter(group => !group.ticket)], closed: all.filter(isClosed)};
}

/** A note can go to a ticket only when its state is known and open. */
const takesNotes = group => !group.ticket || (group.state !== null && !closedStates.has(group.state));

function fullText(row, panel) {
  if (!row.truncated) return el("p", {className: "note-text", text: row.text_preview});
  const read = panel.texts.get(row.id);
  if (read?.text !== undefined) return el("p", {className: "note-text", text: read.text});
  const start = el("p", {className: "note-text", text: `${row.text_preview}…`}), retry = text => failed(text, `text:${row.id}:retry`, () => panel.readText(row.id), read.isTrying);
  if (!read?.error) return [start, note("Loading the rest…", "part-note")];
  if (isGone(read.error)) return [retry(failureText(read.error))]; // Then its start may not be shown either.
  return [start, retry(`This is only the start of the note. ${failureText(read.error)}`)];
}

function noteFacts(row) {
  const delivery = deliveryOf(row);
  return facts([
    ["From", origins[row.origin] ?? words(row.origin)],
    ["Kind", row.purpose && words(row.kind)], // Without a purpose it stands above.
    ["Sent", exactTime(row.created_at)],
    ["Delivery", delivery.more ?? delivery.word],
    ["Acknowledged", exactTime(row.acknowledged_at) ?? "Not yet"],
  ]);
}

/** One copy of a note. Each delivery stands for itself, also when the same note came twice. */
function noteItem(row, panel) {
  const key = `note:${row.id}`, isOpen = panel.isOpen(key), reply = row.expected_response_state;
  const head = el("span", {className: "note-head"}, el("span", {className: "note-sender", text: row.sender}), el("span", {className: "small note-kind", text: row.purpose ? purposeLabel(row.purpose) : words(row.kind)}), timeMark(row.created_at));
  const state = el("span", {className: "note-state"}, mark(deliveryOf(row)), reply ? el("span", {className: "small", text: `Reply: ${words(reply).toLowerCase()}`}) : null);
  const lines = [head, isOpen ? null : el("span", {className: "note-preview", text: row.text_preview}), row.action_requested ? el("span", {className: "note-asks"}, el("b", {text: "Asks: "}), row.action_requested) : null, state];
  return el("li", {data: {item: key}}, fold({key, className: "note-fold", isOpen, onToggle: () => panel.toggleNote(row.id), name: el("span", {className: "note-lines"}, ...lines), content: () => [fullText(row, panel), noteFacts(row)]}));
}

function groupHead(group, panel, level) {
  const {ports} = panel.page, {project, ticket, name, title} = group, text = ticket ? [name, title].filter(Boolean).join(" · ") || "A ticket" : "No ticket";
  const session = panel.agent.id, canSend = panel.canChange(project) && (ports.sendNote || ownerAllowed(panel.page.app, project)) && isCurrent(panel.agent) && takesNotes(group);
  const key = `group:${group.key}`;
  const send = () => {
    if (panel.agent?.id !== session || !panel.canChange(project)) return;
    const current = noteGroups(panel.notes.rows, panel.agent).open.find(item => item.key === group.key);
    if (current && takesNotes(current)) sendToSession(panel, ticket);
  };
  const label = ticket && ports.openTicket ? button(text, () => ports.openTicket(project, ticket), {className: "link", data: {key}}) : el("span", {text});
  return el("div", {className: "group-head"}, el(`h${level}`, {attrs: {tabindex: -1}}, label), el("span", {className: "tally", text: counted(group.rows.length, "note")}),
    canSend && ticket ? button("Send note", send, {className: "link", attrs: {"aria-label": `Send note about ${text}`}, data: {key: `${key}:send`}}) : null);
}

const groupPart = (group, panel, level) => el("section", {className: "note-group", data: {item: `group:${group.key}`}}, groupHead(group, panel, level), el("ul", {className: "sheet"}, ...group.rows.map(row => noteItem(row, panel))));

/** Received, below the current work of the session. */
export function receivedNodes(panel) {
  const {notes} = panel, {open, closed} = noteGroups(notes.rows, panel.agent), count = closed.reduce((sum, group) => sum + group.rows.length, 0);
  const history = fold({key: "received:history", level: 4, name: [el("span", {text: "History"}), el("span", {className: "tally", text: counted(count, "note")})], isOpen: panel.isOpen("received:history"),
    onToggle: () => panel.toggle("received:history"), content: () => closed.map(group => groupPart(group, panel, 5))});
  const retry = () => void panel.read().catch(() => {});
  return el("section", {className: "panel-part", data: {item: "part:received"}},
    el("h3", {text: "Received", attrs: {tabindex: -1}}),
    ...open.map(group => groupPart(group, panel, 4)),
    !notes.rows.length && notes.isRead ? note("No notes yet.", "part-note") : null,
    !notes.isRead && !notes.error ? note("Loading notes…", "part-note") : null,
    notes.error ? failed(failureText(notes.error, false, notes.rows.length ? "shown" : null), "received:retry", retry, notes.isLoading) : null,
    notes.next ? button(notes.isLoading ? "Loading more…" : "Show more notes", () => panel.moreNotes(), {className: "link part-more", data: {key: "received:more"}}) : null,
    closed.length ? history : null);
}
