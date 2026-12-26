/* The page of one request, from top to bottom: who asks and where, what is asked, the file, the answer, and what was answered before. A part without content
 * leaves no heading and no gap. */
import {button, el, note, paragraphs} from "./dom.js";
import {glyph} from "./glyphs.js";
import {failureText} from "./loader.js";
import {answersPart} from "./needs-you-answers.js";
import {answerNote} from "./needs-you-commands.js";
import {exactFile, fileParts, trouble, withheld} from "./needs-you-files.js";
import {commandPart, formPart, questionsPart} from "./needs-you-form.js";
import {isOpen} from "./needs-you-model.js";
import {timeMark} from "./workspace-agents-pieces.js";
import {isDenied} from "./workspace-agents-reads.js";

export const blocks = () => el("span", {className: "state change"}, glyph("change"), el("span", {text: "Blocks work"}));

/** Who asks, and in which ticket. In the narrow layout, where the list is not beside it, also what the row says. */
function firstLine(pane) {
  const {detail, row, page} = pane, {requester, task_id: ticket, blocking, created_at: created} = detail.summary, title = detail.task_title ?? detail.summary.task_key;
  const link = ticket && title ? button(title, () => page.openTicket(pane.row.project_id, pane.detail.summary.task_id), {className: "link", data: {key: "request:ticket"}, attrs: {"aria-label": `Open ticket ${title}`}}) : null;
  const parts = [requester || link ? el("span", {}, requester ? `${requester}${link ? ", in " : ""}` : "In ", link) : null, pane.host.hasStrip ? null : el("span", {text: pane.app.projectName(row.project_id)}),
    el("span", {className: "narrow-only"}, timeMark(created)), blocking && isOpen(detail.summary) ? el("span", {className: "narrow-only"}, blocks()) : null];
  return el("div", {className: "ask-first", data: {item: "first"}}, ...parts.filter(Boolean));
}

/** The state, only when neither the filter nor the answers below say it. */
function stateLine(pane) {
  const {status} = pane.detail.summary, next = () => page.steps.next(), {page} = pane;
  if (status === "canceled") return el("div", {className: "ask-state", data: {item: "state"}}, el("p", {}, el("b", {text: "Canceled."}), " Nothing can be sent."), page.steps.hasNext ? button("Next request", next, {data: {key: "request:next"}}) : null);
  if (status === "snoozed" && page.filter.status !== "snoozed") return el("p", {className: "ask-state", text: "Snoozed", data: {item: "state"}});
  return status === "answered" && !pane.detail.answers.length ? el("p", {className: "ask-state", text: "Answered", data: {item: "state"}}) : null;
}

/** The agent changed the form while the owner was writing. Nothing moves until the owner wants to see it. */
function changedNotice(pane) {
  return el("div", {className: "ask-changed", data: {item: "changed"}}, el("p", {text: "The agent changed this request. Nothing was sent."}),
    button("Show the new version", () => pane.showNewer(), {className: "primary", data: {key: "request:newer"}}));
}

/** What was written for a request that can no longer be answered. It stays readable, so that it can be copied. */
function leftOver(pane) {
  if (pane.host.hasStrip || !pane.draft || pane.draft.isEmpty) return null;
  const {text, explanation} = pane.draft.values, words = [...Object.values(text), explanation].filter(part => part.trim());
  return words.length ? el("section", {className: "ask-left", data: {item: "left"}}, el("h3", {text: "Not sent"}), ...words.map(part => el("p", {text: part}))) : null;
}

/** The part of a browser below the form. A command that was not confirmed stands in the place of what it was sent from. */
function browserParts(pane) {
  const {commands} = pane, lost = commands.notices(["answer"]);
  if (pane.newer) return [changedNotice(pane), ...commands.notices()];
  if (lost.length) return commands.notices();
  if (pane.mode) return [commands.modePart(), ...commands.notices(["manage"])];
  const {reason} = commands, kept = commands.notices(["manage"]);
  return [pane.hasForm ? answerNote(pane) : null, reason ? note(reason, "ask-reason") : null, ...(kept.length ? kept : [commands.answerBar()])];
}

/** A closed request can only be read. */
function closedParts(pane) {
  const {detail, host, commands} = pane;
  return [...(host.hasStrip ? [] : commands.notices()), detail.answers.length ? null : questionsPart(pane), leftOver(pane)];
}

/** In a desktop app the form is here only when it is too long for the strip, and the strip sends it. */
const appParts = pane => [pane.hasForm ? formPart(pane) : null, pane.isLost ? trouble("The app could not show this request.", "request:present", () => void pane.present()) : null];

/** In a browser a question to the agent, or a command that was not confirmed, takes the place of the form. Where nobody can answer, the questions can be read. */
function answerParts(pane) {
  if (!isOpen(pane.detail.summary)) return closedParts(pane);
  if (pane.host.hasStrip) return appParts(pane);
  const isTaken = Boolean(pane.mode) || pane.commands.notices(["answer"]).length > 0, asks = !pane.hasForm ? questionsPart(pane) : isTaken ? null : formPart(pane);
  return [asks, ...browserParts(pane)];
}

/** Without a request: it is gone, it is refused, or it still loads. A command that was not confirmed keeps its Retry and Discard here too. */
function withoutRequest(pane) {
  const kept = pane.host.hasStrip ? [] : pane.commands.notices(), {page} = pane;
  if (pane.isGone) return [note("This request is no longer available."), ...kept, leftOver(pane), page.steps.hasNext ? button("Next request", () => page.steps.next(), {data: {key: "request:next"}}) : null];
  if (pane.error) return [isDenied(pane.error) ? note("Your access does not include this request.") : trouble(failureText(pane.error), "request:retry", () => void page.retry()), ...kept];
  return [note("Loading…", "quiet")];
}

/** Everything of the open request, in reading order. */
export function requestNodes(pane) {
  const {detail, page} = pane, receipt = page.receipt && el("p", {className: "ask-receipt", data: {item: "receipt"}}, glyph("accept"), el("span", {text: page.receipt}));
  if (!detail) return [receipt, ...withoutRequest(pane)];
  return [receipt, pane.error ? trouble("Not up to date", "request:retry", () => void page.retry(), Boolean(page.list.error)) : null, firstLine(pane), stateLine(pane), withheld(pane, ["ticket", "requester"]),
    detail.description ? paragraphs(detail.description, "ask-text-body") : null, detail.command ? commandPart(pane, detail.command, "check") : null, exactFile(pane),
    ...answerParts(pane), ...fileParts(pane), answersPart(pane)];
}
