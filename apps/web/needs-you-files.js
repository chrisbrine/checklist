/* The files of a request: the one that it is about, those that were submitted for a review, and earlier versions. In a browser a press opens the page's own
 * viewer. In a desktop app it asks the app for its verified viewer, and only the app knows whether a look counts. */
import {button, el, note} from "./dom.js";
import {failureText} from "./loader.js";
import {attachmentItem, downloadLink, typeFromName} from "./media-view.js";
import {dateText, sizeText, withheldText} from "./needs-you-model.js";
import {hasTransparentPixels} from "./web-helpers.js";
import {fold} from "./workspace-agents-pieces.js";

const lists = {submitted: "Submitted files", earlier_request: "From earlier questions", earlier_review: "From earlier submissions"};
const earlier = ["earlier_request", "earlier_review"];

/** The server names a file by its ID when it knows no name. */
const nameOf = file => (file.name === file.attachment_id ? "A file without a name" : file.name);

/** A file as the page shows it. A file that was not kept has no address. */
export function fileItem(file, project, selector) {
  const row = {project_id: project, id: file.attachment_id, task_id: file.task_id, display_name: nameOf(file), media_type: file.media_type ?? typeFromName(file.name), version: file.version, sha256: file.sha256};
  return file.kept && file.version && file.sha256 ? attachmentItem(row, selector) : {label: nameOf(file), kind: null, src: null, download: null};
}

export const totalOf = (detail, kind) => Number(detail.file_totals?.[kind] ?? 0);
const rowsOf = (pane, list) => (list === "target" ? pane.detail.files ?? [] : pane.lists.get(`file:${list}`)?.rows ?? []);
const failedLook = pane => () => pane.app.notify("The app did not open this file. Try once more.");

function inspection(pane, file) {
  if (!pane.commands.full || pane.host.hasStrip || !file.kept || !file.version || !file.sha256) return null;
  const request = pane.key;
  return () => {
    if (pane.key !== request || pane.newer || pane.commands.isBusy || !pane.commands.can("answer")) return false;
    const current = pane.detail.files?.find(row => row.attachment_id === file.attachment_id);
    if (!current?.kept || current.version !== file.version || current.sha256 !== file.sha256) return false;
    pane.draft.inspect(file.attachment_id, true);
    pane.draw();
    return true;
  };
}

function look(pane, list, at, trigger) {
  const file = rowsOf(pane, list)[at];
  if (pane.host.can("look")) return pane.host.ask("look", {presentation: pane.draft.presentation, list, file: at}).catch(failedLook(pane));
  return file && pane.viewer.show([{label: null, item: pane.item(file), inspect: list === "target" ? inspection(pane, file) : null}], trigger);
}

/** The file of the request beside an earlier version, at the same size. */
function compare(pane, list, at, trigger) {
  const now = pane.detail.files?.[0], before = rowsOf(pane, list)[at];
  if (pane.host.can("compare")) return pane.host.ask("compare", {presentation: pane.draft.presentation, list, file: at}).catch(failedLook(pane));
  return now && before && pane.viewer.show([{label: "Now", item: pane.item(now), inspect: inspection(pane, now)}, {label: "Before", item: pane.item(before)}], trigger);
}

/** One press compares with the newest earlier version. An app wants a fresh press for that, so there the list opens first and has the button. */
async function compareNewest(pane, trigger) {
  const {row} = pane, list = earlier.find(kind => totalOf(pane.detail, kind) > 0), name = `file:${list}`;
  if (!pane.lists.get(name)?.isRead) {
    if (pane.host.can("compare")) return pane.toggle(name);
    await pane.readList(name);
    if (pane.row !== row) return null; // Another request is open now, or another page.
    if (pane.lists.get(name)?.error) return pane.app.notify("The earlier version could not be read. Try once more.");
    if (!pane.lists.get(name)?.isRead) return null; // Another press started a fresh read.
  }
  const at = rowsOf(pane, list).findIndex(file => file.kept);
  return at < 0 ? pane.app.notify("No earlier version was kept.") : compare(pane, list, at, trigger);
}

function picture(pane, item) {
  const fact = pane.pictures.get(item.src), learn = event => pane.notePicture(item.src, hasTransparentPixels(event.currentTarget) ? "clear" : "full");
  if (item.kind !== "image" || fact === "broken") return null;
  return el("img", {className: fact === "clear" ? "ask-picture clear" : "ask-picture", attrs: {src: item.src, alt: "", decoding: "async"}, on: {load: learn, error: () => pane.notePicture(item.src, "broken")}});
}

const canCompare = pane => Boolean(pane.detail.files?.[0]?.kept);

/** The one file that the request is about. A press anywhere on it looks at it. */
export function exactFile(pane) {
  const [file] = pane.detail.files ?? [];
  if (!file) return null;
  const item = pane.item(file), fileName = nameOf(file), canLook = pane.host.can("look") || item.kind, hasEarlier = file.kept && earlier.some(kind => totalOf(pane.detail, kind) > 0);
  if (!file.kept) return el("div", {className: "ask-file"}, el("p", {className: "ask-file-name", text: fileName}), note("This file is no longer kept.", "small quiet"));
  const words = el("span", {className: "ask-file-words"}, el("span", {className: "ask-file-name", text: fileName}), el("span", {className: "small quiet", text: sizeText(file.size)}));
  const isBroken = pane.pictures.get(item.src) === "broken";
  return el("div", {className: "ask-file", data: {item: "file"}},
    canLook ? el("button", {className: "ask-look", attrs: {type: "button", "aria-label": `Look at ${fileName}`}, data: {key: "file:look"}, on: {click: event => look(pane, "target", 0, event.currentTarget)}}, picture(pane, item), words) : words,
    isBroken ? note("This file could not be shown.", "small quiet") : null,
    hasEarlier || !canLook ? el("div", {className: "ask-buttons"}, hasEarlier ? button("Compare", event => void compareNewest(pane, event.currentTarget), {data: {key: "file:compare"}, attrs: {"aria-label": `Compare ${fileName} with the earlier version`}}) : null,
      canLook ? null : downloadLink(item)) : null);
}

/** Neither the name nor the size of the file above is repeated. Of its earlier versions the date tells them apart. */
function rowWords(pane, list, file) {
  const now = pane.detail.files?.[0], date = dateText(file.recorded_at), isNow = list === "submitted" && now?.attachment_id === file.attachment_id && now.version === file.version;
  const name = isNow ? "The file above" : list !== "submitted" && now?.name === file.name && date ? date : nameOf(file);
  const size = file.kept ? sizeText(file.size) : "This earlier file was not kept.";
  return {name, facts: [isNow ? null : size, name === date ? null : date].filter(Boolean).join(" · ")};
}

/** One line of a list. A file that was not kept says so, and has nothing to press. */
function fileRow(pane, list, file, at) {
  const item = pane.item(file), key = `${list}:${at}`, {name, facts} = rowWords(pane, list, file);
  const act = (label, press, kind) => button(label, event => press(pane, list, at, event.currentTarget), {className: "link", attrs: {"aria-label": `${label}: ${nameOf(file)}, ${name}`}, data: {key: `${kind}:${key}`}});
  return el("li", {data: {item: `row:${list}:${file.id}`}}, el("span", {className: "ask-file-name", text: name}), el("span", {className: "small quiet", text: facts}),
    file.kept && (pane.host.can("look") || item.kind) ? act("Look", look, "look") : null,
    file.kept && !pane.host.can("look") && !item.kind ? downloadLink(item) : null,
    file.kept && list !== "submitted" && canCompare(pane) ? act("Compare", compare, "compare") : null);
}

/** What went wrong with a read, and one press to try again. When the list beside it says the same, only the narrow layout needs it here. */
export function trouble(text, key, onRetry, isBeside = false) {
  return el("div", {className: isBeside ? "ask-trouble narrow-only" : "ask-trouble", data: {item: key}}, el("p", {text}), button("Try now", onRetry, {data: {key}}));
}

/** What a long list has so far, what went wrong, and its next page. */
export function listParts(pane, name, rows, {loading, more}) {
  const list = pane.lists.get(name), again = () => void pane.readList(name);
  if (!list?.isRead && !list?.error) return [note(loading, "small quiet")];
  return [...rows, list.error ? trouble(failureText(list.error), `${name}:retry`, again) : null,
    list.next ? button(list.isLoading ? "Loading…" : more, () => void pane.readList(name, true), {className: "link", data: {key: `${name}:more`}}) : null];
}

function fileList(pane, kind) {
  const total = totalOf(pane.detail, kind), name = `file:${kind}`;
  if (!total) return null;
  const content = () => {
    const {rows} = pane.lists.get(name) ?? {rows: []};
    const list = rows.length ? [el("ul", {className: "ask-files"}, ...rows.map((file, at) => fileRow(pane, kind, file, at)))] : [];
    return [kind === "submitted" ? note("Your answer counts for the review as a whole. These files are for reading.", "small quiet") : null, ...listParts(pane, name, list, {loading: "Loading files…", more: "Show more files"})];
  };
  return fold({key: name, level: 3, isOpen: pane.opened.has(name), onToggle: () => void pane.toggle(name), content, name: [el("span", {text: lists[kind]}), el("span", {className: "ask-count", text: total.toLocaleString()})]});
}

/** The lists of files, each with its own count and its own pages. Files that the reader may not see are named, never left out in silence. */
export const fileParts = pane => [...Object.keys(lists).map(kind => fileList(pane, kind)), withheld(pane, ["files"])];

export function withheld(pane, only) {
  const text = withheldText(pane.detail.withheld, only);
  return text ? note(text, "small quiet") : null;
}
