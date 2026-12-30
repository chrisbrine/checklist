/* What was answered before: each answer with the words of the form that it answered, its files, and who received it. */
import {button, el, note} from "./dom.js";
import {answerWord, dateText, deliveryWord, isEqualText, noteWord, sizeText, valueTexts} from "./needs-you-model.js";
import {listParts, withheld} from "./needs-you-files.js";
import {fold} from "./workspace-agents-pieces.js";

const newestFirst = answers => [...answers].sort((one, other) => Date.parse(other.created_at) - Date.parse(one.created_at));

function pair(term, texts, isQuiet = false) {
  return [el("dt", {className: isQuiet ? "visually-hidden" : null, text: term}), ...texts.map(text => el("dd", {className: isQuiet ? "whole" : null, text}))];
}

/** One question with what was answered. An older server leaves out what was chosen in an approval, and then the page does not make something up. */
function valuePairs(value, answer, title) {
  const field = answer.fields?.find(one => one.id === value.field_id), files = value.files.map(file => [file.display_name, sizeText(file.size)].filter(Boolean).join(" · "));
  const texts = [...valueTexts(value, field), ...files];
  return texts.length ? pair(field?.label ?? "Answer", texts, !field || isEqualText(field.label, title)) : [];
}

const receiver = row => el("li", {attrs: {"aria-label": "Receiver " + row.place + " · " + (row.name ?? "Unknown") + " · " + deliveryWord(row.state)}}, el("span", {text: row.name ?? "A receiver"}), el("span", {className: "quiet", text: ` · ${deliveryWord(row.state)}`}));

/** The first receivers stand with the answer. All of them are read when somebody asks, for this answer only. */
function receivers(pane, answer) {
  const name = `receivers:${answer.id}`, all = pane.lists.get(name), total = Number(answer.recipient_total ?? 0), rows = all?.isRead ? all.rows : answer.recipients ?? [];
  if (!total && !rows.length) return [];
  const act = (label, press, key) => button(label, press, {className: "link", data: {key: `${name}:${key}`}});
  return [rows.length ? el("ul", {className: "ask-receivers", attrs: {"aria-label": "Receivers"}}, ...rows.map(receiver)) : null,
    !all && total > rows.length ? act(`All ${total.toLocaleString()} receivers`, () => void pane.readList(name), "all") : null,
    all ? el("div", {className: "ask-buttons"}, ...listParts(pane, name, [], {loading: "Loading receivers…", more: "Show more receivers"}), all.isRead ? act("Refresh receivers", () => void pane.readList(name), "refresh") : null) : null];
}

const lostForms = {not_kept: "The question of this answer was not kept.", too_large: "The form of this answer is too large to show here."};

function answerPart(pane, answer) {
  const {title} = pane.summary, pairs = answer.values.flatMap(value => valuePairs(value, answer, title)), lost = lostForms[answer.form];
  return el("li", {className: "ask-answer", data: {item: `answer:${answer.id}`}},
    el("p", {className: "ask-answer-head"}, el("b", {text: answerWord(answer)}), ` · ${dateText(answer.created_at)}`),
    lost ? note(lost, "small quiet") : null,
    el("dl", {className: "ask-pairs"}, ...pairs, ...(answer.explanation ? pair(noteWord(answer), [answer.explanation]) : [])),
    ...receivers(pane, answer));
}

/** The newest answers came with the request. All of them are read page by page, to the first one. */
function answerRows(pane) {
  const all = pane.lists.get("answers:all"), total = Number(pane.detail.answer_total ?? 0), known = pane.detail.answers, rows = newestFirst(all?.isRead ? all.rows : known);
  const list = el("ul", {className: "ask-answers"}, ...rows.map(answer => answerPart(pane, answer)));
  if (all) return [list, ...listParts(pane, "answers:all", [], {loading: "Loading answers…", more: "Show earlier answers"})];
  return [list, total > known.length ? button(`All ${total.toLocaleString()} answers`, () => void pane.readList("answers:all"), {className: "link", data: {key: "answers:all"}}) : null];
}

/** An older server gives the labels of the present form only. An answer to another form then has none, and says so. */
const withOldForms = pane => pane.detail.answers.map(answer => ({...answer, fields: answer.form_revision === pane.summary.form_revision ? pane.detail.fields : null, form: answer.form_revision === pane.summary.form_revision ? undefined : "not_kept"}));

export function answersPart(pane) {
  const {detail, isOld} = pane, total = Math.max(Number(detail.answer_total ?? 0), detail.answers.length);
  if (!total) return null;
  const content = () => (isOld ? [el("ul", {className: "ask-answers"}, ...newestFirst(withOldForms(pane)).map(answer => answerPart(pane, answer))), note("Earlier answers need a newer server.", "small quiet")]
    : [...answerRows(pane), withheld(pane, ["recipients"])]);
  return fold({key: "answers", level: 3, isOpen: pane.opened.has("answers"), onToggle: () => pane.toggle("answers"), content, name: [el("span", {text: "Earlier answers"}), el("span", {className: "ask-count", text: total.toLocaleString()})]});
}
