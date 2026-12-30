import {requestAlias} from "./desktop-restored.js";
/* The form of a request: one part for each question, with its choices or its text. In a desktop app each part also says whether the text is safe. */
import {button, el, note} from "./dom.js";
import {referencePicker} from "./needs-you-reference.js";
import {inspection} from "./owner-request-files.js";
import {draftEvents, draftWarning, requestKey} from "./owner-drafts.js";
import {choiceField, textField} from "./needs-you-fields.js";
import {isEqualText, isFileField, optionsOf, sizeText} from "./needs-you-model.js";
import {commandWords, plain} from "./needs-you-text.js";

const lossWords = {full: "Not saved. The store for drafts on this computer is full. If Checklist stops, this text is lost.", disk: "Not saved. The disk refused it. If Checklist stops, this text is lost."};
const markWords = {saved: "Saved", slow: "Saving…"};

/** What the app says about the text of a field. "Saved" shows only where the owner is. */
function safety(pane, field, id) {
  const mark = pane.draft.mark(field.id);
  if (!mark) return null;
  const text = mark.state === "unsaved" ? lossWords[mark.reason] ?? "Not saved. The app did not take it." : markWords[mark.state] ?? "";
  const other = mark.other === null ? null : el("p", {className: "ask-other"}, `Also written in another window: “${plain(mark.other)}”`,
    button("Use this", () => pane.draft.settle(field.id, true), {className: "link", data: {key: `field:${field.id}:use`}}), button("Remove", () => pane.draft.settle(field.id, false), {className: "link", data: {key: `field:${field.id}:drop`}}));
  return el("div", {className: "ask-safety", attrs: {id}, data: {state: mark.state ?? "none"}}, el("p", {text}), other);
}

function textArea(pane, field, {label, rows, describedBy}) {
  const draft = requestKey(pane.summary, field.id);
  const read = () => pane.draft.text(field.id);
  return textField("textarea", {className: "ask-text", attrs: {rows, "aria-label": label, "aria-describedby": describedBy, readonly: !pane.draft.isReady || pane.commands.isBusy || Boolean(pane.newer)},
    data: {key: `field:${field.id}:text`, draftKey: JSON.stringify(draft)}, on: draftEvents(draft, read, text => pane.write(field.id, {text}), () => requestAlias(pane.detail, field.id))}, read);
}

function pick(pane, field, value, isOn) {
  if (!field.multiple || field.kind !== "choice") return isOn ? [value] : [];
  const kept = pane.draft.chosen(field.id).filter(id => id !== value);
  return isOn ? [...kept, value] : kept;
}

/** One choice. The whole row is its target. */
function optionRow(pane, field, [value, text], name) {
  const type = field.multiple && field.kind === "choice" ? "checkbox" : "radio";
  const input = choiceField({attrs: {type, name, checked: pane.draft.chosen(field.id).includes(value), disabled: !pane.draft.isReady || pane.commands.isBusy || Boolean(pane.newer)}, data: {key: `field:${field.id}:${value}`},
    on: {change: event => pane.write(field.id, {chosen: pick(pane, field, value, event.currentTarget.checked)})}});
  return el("label", {className: "ask-option"}, input, el("span", {text}));
}

/** An answer in the owner's own words takes the place of a single choice. */
function ownAnswer(pane, field, describedBy) {
  if (!field.allow_custom) return null;
  const part = `own:${field.id}`, isShown = pane.opened.has(part) || pane.draft.text(field.id);
  if (isShown) return textArea(pane, field, {label: "Your own answer", rows: 1, describedBy});
  const open = () => { pane.toggle(part); pane.showField(field.id, "textarea"); };
  return button("Other answer…", open, {className: "link", attrs: {disabled: !pane.draft.isReady}, data: {key: `field:${field.id}:other`}});
}

const fileWords = {checking: "Sending…", unsure: "Not certain that this file arrived", beside: "Not added, because the list changed", earlier: "From the version before"};

/** A file that the owner chose. The app holds it, and the page only names it. */
function chosenFile(pane, field, file, at) {
  const act = (kind, label) => button(label, () => pane.askFile(kind, field.id, at), {className: "link", attrs: {"aria-label": `${label}: ${file.name}`}, data: {key: `field:${field.id}:${kind}:${at}`}});
  const details = [sizeText(file.size), file.local ? "stays on this Mac" : null, fileWords[file.state]].filter(Boolean).join(" · ");
  const relinkLabel = file.kind === "directory" ? "Find the folder again…" : "Find the file again…";
  return el("li", {}, el("span", {className: "ask-file-name", text: file.name}), el("span", {className: "small quiet", text: details}),
    file.state === "unsure" ? act("check_file", "Check again") : null,
    file.state === "added" && file.local && pane.host.can("relink_file") ? act("relink_file", relinkLabel) : null,
    ["beside", "earlier"].includes(file.state) ? act("choose_file", "Use it here") : null, act("remove_file", "Remove"));
}

function filePart(pane, field, describedBy) {
  if (pane.commands.full) return [referencePicker(pane, field), field.explains_file ? textArea(pane, field, {label: field.label, rows: 2, describedBy}) : null];
  if (field.kind === "directory" && !pane.host.can("relink_file")) return [note("This needs a folder. An uploaded copy cannot hold one.", "small quiet")];
  const {items} = pane.draft.files(field.id);
  const label = field.kind === "directory" ? "Choose folder on this Mac…" : "Choose file…";
  return [items.length ? el("ul", {className: "ask-files"}, ...items.map((file, at) => chosenFile(pane, field, file, at))) : null,
    button(label, () => pane.askFile("choose_file", field.id), {attrs: {disabled: !pane.draft.isReady}, data: {key: `field:${field.id}:choose`}}),
    field.explains_file ? textArea(pane, field, {label: `About the file: ${field.label}`, rows: 1, describedBy}) : null];
}

function answerPart(pane, field, name, describedBy) {
  if (isFileField(field)) return filePart(pane, field, describedBy);
  if (field.kind === "text") return [textArea(pane, field, {label: "Your answer", rows: 3, describedBy})];
  return [...optionsOf(field).map(option => optionRow(pane, field, option, name)), ownAnswer(pane, field, describedBy)];
}

/** A check that the owner should run. The folder is a path on a machine and never comes to this page. What is copied is what stands here, letter by letter. */
export function commandPart(pane, command, key) {
  const {shown, isShortened} = commandWords(command);
  const copy = event => navigator.clipboard.writeText(event.currentTarget.closest("section").querySelector("code").textContent).then(() => pane.app.notify("Command copied."), () => pane.app.notify("The command could not be copied."));
  const fact = (name, text) => (text ? el("p", {}, el("span", {className: "quiet", text: `${name}: `}), text) : null);
  return el("section", {className: "ask-check", data: {item: key}}, el("h3", {text: "Run this check"}), el("pre", {}, el("code", {text: shown})),
    isShortened ? note("This command had characters that nobody can see. They were left out.", "small quiet") : null,
    pane.host.hasStrip ? null : button("Copy command", copy, {data: {key: `${key}:copy`}}), fact("Expected", command.expected), fact("Why", command.reason),
    command.has_folder && !pane.host.hasStrip ? note("The folder is shown in the desktop app.", "small quiet") : null);
}

/** The words of a question. They are only for a screen reader when the title above says the same. */
const prompt = (tag, pane, field) => el(tag, {className: isEqualText(field.label, pane.summary.title) ? "visually-hidden" : "ask-prompt"},
  el("span", {text: field.label}), field.required ? null : el("span", {className: "small quiet", text: " Optional"}));

function question(pane, field, at) {
  const name = `ask-${at}`, mark = safety(pane, field, `${name}-safety`), before = pane.before.get(field.id), isAskedHere = field.command && field.command.text !== pane.detail.command?.text;
  return [prompt("legend", pane, field),
    isAskedHere ? commandPart(pane, field.command, `check:${field.id}`) : null, ...answerPart(pane, field, name, mark && mark.id),
    draftWarning(requestKey(pane.summary, field.id)), before ? note(`Before: ${before}`, "small quiet") : null, mark];
}

/** What stands in one question now, or null when the page has no such question. */
export function questionParts(pane, id) {
  const at = pane.detail?.fields.findIndex(field => field.id === id) ?? -1;
  return at < 0 ? null : question(pane, pane.detail.fields[at], at).filter(Boolean);
}

/** The questions with their fields. */
export const formPart = pane => el("div", {className: "ask-form", attrs: {role: "group", "aria-label": "Your answer"}, data: {item: "form"}},
  inspection(pane), ...pane.detail.fields.map((field, at) => el("fieldset", {className: "ask-question", data: {item: `question:${field.id}`}}, ...question(pane, field, at))));

/** The questions where nobody can answer them: their words and what could be chosen. */
export function questionsPart(pane) {
  const parts = pane.detail.fields.map(field => {
    const isTitle = isEqualText(field.label, pane.summary.title), choices = field.kind === "choice" ? field.options : [];
    return isTitle && !choices.length ? null : el("li", {}, prompt("p", pane, field), choices.length ? el("ul", {className: "ask-choices"}, ...choices.map(({label}) => el("li", {text: label}))) : null);
  }).filter(Boolean);
  return parts.length ? el("ul", {className: "ask-questions", data: {item: "questions"}}, ...parts) : null;
}
