/* The details pane of Media review: everything about one item, and about the round itself. */
import {button, el, facts, note} from "./dom.js";
import {stateMark, states} from "./glyphs.js";
import {candidateName, day, suggestionLine} from "./media-cards.js";
import {arrangement} from "./media-pieces.js";
import {mediaCards, originalItem} from "./media-view.js";

const section = (title, ...children) => {
  const shown = children.flat().filter(Boolean);
  return shown.length ? el("section", {className: "detail-section"}, el("h3", {text: title}), ...shown) : null;
};
const plain = value => (value === true ? "Yes" : value === false ? "No" : value);
const adviceStates = {current: null, dismissed: "Dismissed", outdated: "For an earlier take"};

function decisionPart({decision}, shown) {
  if (!decision) return null;
  const choice = candidateName(shown, decision.candidate);
  return section(decision.current ? "Decision" : "Earlier decision", stateMark(decision.disposition, ` · ${day(decision.decided_at)}`),
    choice ? note(choice) : null, decision.note ? el("p", {className: "take-note", text: decision.note}) : null,
    decision.current ? null : note("The take changed after this decision.", "hint"));
}

function advicePart(advice, shown) {
  return section("Suggestions", ...advice.map(({suggestion, state, created_at: time}) => el("div", {className: "record"},
    suggestionLine(suggestion, shown), el("p", {className: "micro quiet", text: [day(time), adviceStates[state]].filter(Boolean).join(" · ")}))));
}

function filesPart(item, ctx) {
  const items = item.originals.map(file => originalItem(item, file, ctx.selector)), cards = mediaCards(items, ctx.media);
  const missing = item.missing.map(file => note(`“${file.label}” is not available.`, "warning"));
  return section("Files", ...items.map((one, at) => el("div", {className: "record"}, el("p", {className: "record-title", text: one.label}), cards[at])), ...missing);
}

const textsPart = ({texts, review}) => section("Texts", ...texts.map(text => el("div", {}, el("h4", {text: text.candidate && !text.reference && review.candidates > 1 ? `${text.label}, candidate ${text.candidate}` : text.label}),
  el("p", {className: "take-note", text: text.text}), text.truncated ? note("Cut. The whole text is in Closer look on the desktop.", "hint") : null)));

function followUpPart(followUp, ctx) {
  if (!followUp) return null;
  const words = followUp.kind === "ticket" ? "A ticket was made for the changes." : "The agent that made this take changes it.";
  return section("After the decision", note(words), followUp.task ? el("p", {}, ctx.ticketLink(followUp.task)) : null, followUp.reason ? el("p", {className: "take-note", text: followUp.reason}) : null);
}

/** Everything that the page knows about one item. */
export function itemDetails({summary: item, advice, follow_up: followUp}, rounds) {
  const ctx = rounds.page.context(), {header} = ctx, shown = arrangement(ctx.core, item, header.layout), labels = new Map(header.fields.map(field => [field.id, field.label]));
  const task = item.task ?? header.summary.task, mark = stateMark(item.disposition);
  mark.dataset.version = item.target_id;
  return [mark, item.hint ? section("Look at", el("p", {className: "take-note", text: item.hint})) : null,
    decisionPart(item, shown), advicePart(advice, shown), textsPart(item), filesPart(item, ctx),
    section("Facts", facts([["Title", item.title], ...item.metadata.map(({field_id: id, value}) => [labels.get(id) ?? id, plain(value)]),
      ["State", states[item.disposition].word], ["Published", item.published ? "Yes" : "No"], ["Rate", shown.rate ? `${shown.rate} fps` : null]])),
    task ? section("Ticket", el("p", {}, ctx.ticketLink(task), task.status_name ? el("span", {className: "quiet", text: ` ${task.status_name}`}) : null)) : null,
    followUpPart(followUp, ctx)].filter(Boolean);
}

function listEnd(name, words, rounds) {
  const {next, error} = rounds.details.list(name);
  return [error ? note(error, "warning") : null, next ? button(words, () => void rounds.details.moreOf(name), {data: {key: `more:${name}`}}) : null];
}

/** What was sent, and to which tickets. It stays as it was sent, also when an item has another ticket now. */
function receipt(rounds, ctx) {
  const {header, details} = rounds;
  const {result, summary} = header, {rows} = details.list("tickets");
  if (!result.sent_at) {
    return ["closed", "archived"].includes(summary.state) ? section("Result", note("The result was not sent before this round closed.")) : null;
  }
  return section("Result sent", note(`${day(result.sent_at)}${Number(result.ticket_count) ? ` · ${ticketCount(result)}` : ""}`),
    rows.length ? el("ul", {className: "receipt"}, ...rows.map(task => el("li", {}, ctx.ticketLink(task), el("span", {className: "quiet", text: ` ${task.title ?? ""}`})))) : null, ...listEnd("tickets", "More tickets", rounds));
}

export const ticketCount = ({ticket_count: count, tickets}) => (count === "1" ? tickets[0]?.key ?? "1 ticket" : `${count} tickets`);

const directionKinds = {rubric: "What counts", direction: "Direction", project: "Project"};

/** The round: what counts in it, the owner's directions, and the receipt of its result. */
export function roundDetails(rounds) {
  const {header, details} = rounds, ctx = rounds.page.context(), {summary} = header, {rows} = details.list("directions");
  return [header.cancel_reason ? section("Why it was canceled", el("p", {className: "take-note", text: header.cancel_reason})) : null,
    receipt(rounds, ctx),
    header.rubric ? section("What counts in this round", el("p", {className: "take-note", text: header.rubric})) : null,
    section(`Directions (${header.direction_count})`, rows.length ? el("ul", {className: "records"}, ...rows.map(row => el("li", {className: "record"},
      el("p", {className: "micro quiet", text: `${directionKinds[row.kind]} · ${day(row.created_at)}`}), el("p", {className: "take-note", text: row.text}),
      row.truncated ? note("This is the start of the text.", "hint") : null))) : note("No directions.", "hint"), ...listEnd("directions", "More directions", rounds)),
    header.predecessor_round_id ? section("Earlier round", button("Open the round before this one", () => void rounds.open(header.predecessor_round_id), {className: "link", data: {key: "round:before"}})) : null,
    section("Facts", facts([["Review type", summary.type_title], ["Items", summary.item_count], ["Started", day(summary.created_at)]]))].filter(Boolean);
}
