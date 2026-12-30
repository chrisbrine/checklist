/* The cards of a review round: the pictures first, then what an agent advises, then what helps to judge them. */
import {choiceWord, glyph, stateMark} from "./glyphs.js";
import {button, el, note} from "./dom.js";
import {playhead} from "./media-playback.js";
import {reviewControls} from "./owner-media-card.js";
import {desktop} from "./media-host.js";
import {arrangement, documentsOf, pictureSlot, smallSlot, soundsOf} from "./media-pieces.js";
import {downloadLink, originalItem} from "./media-view.js";

const dayFormat = new Intl.DateTimeFormat("en-GB", {day: "numeric", month: "long"});
const yearFormat = new Intl.DateTimeFormat("en-GB", {day: "numeric", month: "long", year: "numeric"});

/** A date in the reader's own time zone, with its year when that is another one. */
export function day(time) {
  const date = new Date(time);
  if (Number.isNaN(date.getTime())) return "";
  return (date.getFullYear() === new Date().getFullYear() ? dayFormat : yearFormat).format(date);
}

/** The name of a candidate, as its caption has it. The server also gives the place of an only candidate. There was no choice then, so it gets no name. */
export function candidateName(shown, place) {
  if (!place || shown.candidates < 2) return null;
  return shown.main.find(({file}) => file && !file.reference && file.candidate === place)?.label ?? `Candidate ${place}`;
}

/** What an agent suggests, as text and as advice. It never reads like a decision. */
export function suggestionLine(advice, shown, {isQuiet = false, author = true} = {}) {
  const choice = candidateName(shown, advice.candidate) ?? choiceWord(advice.disposition);
  const from = advice.author ? advice.author : "the agent that prepared this round";
  return el("div", {className: "suggestion"}, glyph("advice"), el("p", {},
    el("b", {className: isQuiet ? "visually-hidden" : "", text: `Suggested: ${choice}. `}), el("span", {className: "take-note", text: advice.note}),
    author ? el("span", {className: "quiet", text: ` ${advice.source === "check" ? "From checks. " : ""}Advice from ${from}.`}) : null));
}

/** Whether the strip of the desktop app shows all advice for this item now. Then the card does not say it again. The details always do. */
function isInStrip(row, {rounds, header: {summary}}) {
  return desktop().can("strip") && row.id === rounds.currentId && ["pending", "stale"].includes(row.disposition) && ["draft", "open"].includes(summary.state) && !summary.type_retired;
}

function adviceParts(row, shown, ctx) {
  const advice = row.review.suggestion;
  if (!advice) return [];
  const parts = [suggestionLine(advice, shown, {isQuiet: Boolean(advice.candidate) && !ctx.layout.loops}), ...otherAdvice(row, shown, ctx)];
  // What the strip says leaves an empty place here. Else each new current take would change the size of its pictures.
  return isInStrip(row, ctx) ? [el("div", {className: "in-strip", attrs: {inert: true, "aria-hidden": "true"}}, ...parts)] : parts;
}

/** All current suggestions of an item, each with its own choice, note and author. The newest stands there already. */
function otherAdvice(row, shown, ctx) {
  const {details} = ctx.rounds, more = row.advice_count - 1, isOpen = details.openAdvice.has(row.id), read = details.items.get(row.id);
  if (more < 1) return [];
  const words = isOpen ? "Hide the other suggestions" : `${more} more suggestion${more === 1 ? "" : "s"}`;
  const toggle = button(words, () => void details.toggleAdvice(row), {className: "link", data: {key: `advice:${row.id}`}, attrs: {"aria-expanded": isOpen ? "true" : "false"}});
  if (!isOpen) return [toggle];
  const others = read?.data?.advice.filter(advice => advice.state === "current").slice(1).map(({suggestion}) => suggestionLine(suggestion, shown));
  return [...(others ?? [note(read?.error ?? "Loading the other suggestions…", read?.error ? "warning" : "quiet")]), toggle];
}

/** The hint of the item, three lines high until the reader wants more. */
function hint(row, ctx) {
  if (!row.hint) return null;
  const isOpen = ctx.rounds.details.openHints.has(row.id);
  const text = el("p", {className: isOpen ? "hint-text" : "hint-text clamped"}, el("b", {text: "Look at: "}), el("span", {text: row.hint}));
  if (row.hint.length < 140) return text;
  return el("div", {}, text, button(isOpen ? "Less" : "More", () => ctx.rounds.details.toggleHint(row), {className: "link", data: {key: `hint:${row.id}`}, attrs: {"aria-expanded": isOpen ? "true" : "false"}}));
}

/** The decision that an earlier take of this item got. It says nothing about the one that waits now. */
function earlierDecision({decision}) {
  if (!decision || decision.current) return null;
  const words = `Earlier decision: ${stateWords(decision.disposition)}, ${day(decision.decided_at)}.`;
  return el("p", {className: "small quiet"}, el("span", {text: words}), decision.note ? el("span", {className: "take-note", text: ` “${decision.note}”`}) : null);
}

/** The name of a file or text: its candidate when there are several, else its own. */
const partName = (row, {candidate, reference}, own) => (reference?.label ?? (candidate && row.review.candidates > 1 ? `Candidate ${candidate}` : own));

const stateWords = disposition => ({accepted: "Accepted", changes_requested: "Changes requested", needs_look: "Needs look", excluded: "Excluded"})[disposition];

function otherPieces(row, shown, ctx) {
  if (!shown.others.length) return null;
  return el("div", {className: "others"}, ...shown.others.map(piece => smallSlot(row, piece, ctx, {key: `other:${piece.index}`, name: `${piece.label}, ${shown.label}`, rate: shown.rate})));
}

function soundRow(row, file, ctx) {
  const item = originalItem(row, file, ctx.selector), label = partName(row, file, file.filename);
  return el("li", {className: "sound"}, el("span", {className: "take-label", text: label}), ctx.sounds.player(item), el("span", {className: "micro quiet", text: file.filename}), downloadLink(item));
}

const paragraphs = text => text.split(/\n{2,}/);

/** Texts side by side. Parts that are equal in all of them step back, so that the differences stand out. */
function textColumns(row) {
  if (!row.texts.length) return null;
  const all = row.texts.map(({text}) => new Set(paragraphs(text))), isSame = part => all.length > 1 && all.every(parts => parts.has(part));
  return el("div", {className: "texts"}, ...row.texts.map(one => el("section", {className: one.reference ? "text reference" : "text"},
    el("h4", {text: partName(row, one, one.label)}),
    ...paragraphs(one.text).map(part => el("p", {className: isSame(part) ? "same" : null, text: part})),
    one.truncated ? el("p", {className: "small quiet", text: "This is the start of the text. Details has the rest."}) : null)));
}

function files(row, shown, ctx) {
  const items = documentsOf(row).map(file => originalItem(row, file, ctx.selector)), named = shown.rest.filter(file => !documentsOf(row).includes(file) && !soundsOf(row).includes(file));
  if (!items.length && !named.length) return null;
  return el("ul", {className: "file-list"}, ...items.map(item => el("li", {}, el("span", {text: item.label}), downloadLink(item))),
    named.length ? el("li", {className: "small quiet", text: `More in the details: ${named.map(file => file.filename).join(", ")}`}) : null);
}

function example(row, ctx) {
  const shown = arrangement(ctx.core, {...row, review: {candidates: 1, frame_rate: null}}, {kind: "generic"}), piece = shown.main.find(one => one.file), [first] = row.texts;
  const open = () => ctx.look({...row, id: row.item_id}, shown, null);
  return el("li", {}, piece ? smallSlot(row, piece, ctx, {key: "example", name: row.title}) : el("p", {className: "example-text", text: first?.text ?? row.originals[0]?.filename}),
    button(row.title, open, {className: "link", data: {key: `example:${row.id}`}}), el("p", {className: "micro quiet", text: `${row.round_title} · ${day(row.decided_at)}`}));
}

/** What the search for examples says: it looks on, it failed, or nothing is left. */
function searchWords({isLooking, error, rows, next}) {
  if (isLooking) return el("p", {className: "small quiet", text: "Looking through earlier rounds…"});
  if (error) return note(error, "warning");
  return rows.length || next ? null : el("p", {className: "small quiet", text: "No past approved example yet."});
}

/** Pictures of earlier rounds beside this one. They help to compare and approve nothing. */
function examples(row, ctx) {
  const {details} = ctx.rounds, found = details.examples.get(row.id);
  if (!found) return null;
  const more = () => void details.lookForExamples(row);
  return el("section", {className: "examples", attrs: {"aria-label": "Past approved examples"}},
    el("p", {className: "small"}, el("b", {text: "Past approved examples "}), el("span", {className: "quiet", text: "For comparison only."})),
    found.rows.length ? el("ul", {}, ...found.rows.map(one => example(one, ctx))) : null,
    searchWords(found),
    !found.isLooking && (found.next || found.error) ? button(found.error ? "Try again" : "More", more, {className: "link", data: {key: `examples:more:${row.id}`}}) : null);
}

/** A read-only summary of the selected card. Rebuild it from the latest row on each refresh. */
export function quickDetails(page) {
  const {rounds, quick} = page, row = rounds.current, ctx = page.context(), {summary} = ctx.header;
  const shown = arrangement(ctx.core, row, ctx.layout), task = row.task ?? summary.task;
  const link = desktop().can("round_sheets") && !summary.type_retired && ["draft", "open"].includes(summary.state);
  const act = callback => () => { quick.close(); callback(); };
  return [el("h3", {text: shown.label}), stateMark(row.disposition, decided(row, shown)),
    row.hint ? note(row.hint) : null, row.review.suggestion ? suggestionLine(row.review.suggestion, shown) : null,
    row.decision?.note ? note(row.decision.note) : null,
    el("div", {className: "links"}, ctx.ticketLink(task, "quick-ticket"),
      link ? button("Link ticket…", act(() => page.openSheet("link_item_ticket")), {className: "link", data: {key: "quick-link"}}) : null,
      button("Full details", act(() => page.openDetails(row, null)), {className: "link", data: {key: "quick-full"}}),
      button("Close", () => quick.close(), {data: {key: "quick-close"}, attrs: {autofocus: true}}))];
}

function links(row, shown, ctx) {
  const key = name => ({className: "link", data: {key: `${name}:${row.id}`}}), isOpen = ctx.rounds.details.examples.has(row.id);
  return el("div", {className: "links"},
    button("Past approved", () => void ctx.rounds.details.toggleExamples(row), {...key("examples"), attrs: {"aria-expanded": isOpen ? "true" : "false", "aria-label": `Past approved examples for ${shown.label}`}}),
    button("Details", event => ctx.openDetails(row, event.currentTarget), {...key("item"), attrs: {"aria-label": `Details of ${shown.label}`}}),
    row.originals.length ? button("Closer look…", () => ctx.look(row, shown, null), {...key("look"), attrs: {"aria-label": `Closer look at ${shown.label}`}}) : null);
}

function decided({disposition, decision}, shown) {
  if (!decision?.current) return "";
  const words = [candidateName(shown, decision.candidate), day(decision.decided_at)].filter(Boolean);
  return disposition === decision.disposition ? words.map(word => ` · ${word}`).join("") : "";
}

/** A press on a control or a picture belongs to that part. Beside the strip of a desktop app it also makes the item the current one, or the strip
 * would name another one than the owner just touched. */
export const takesPress = ({target}) => desktop().can("strip") || !target.closest("button, a, audio, input, video, .opens");

/** One item of the round. The card of the current one is marked, and a press on any other makes it the current one. */
export function itemCard(row, ctx) {
  const {rounds, core, layout, level} = ctx, shown = arrangement(core, row, layout), id = `item-${row.id}`, isCurrent = row.id === rounds.currentId;
  const notes = [...adviceParts(row, shown, ctx), hint(row, ctx), otherPieces(row, shown, ctx), earlierDecision(row)].filter(Boolean);
  const pictures = pictureSlot(row, shown, ctx), sounds = soundsOf(row).filter(file => !layout.loops || shown.rest.includes(file));
  return el("article", {className: `card ${layout.loops ? "take" : "still"}`, data: {item: row.id, version: row.target_id}, attrs: {"aria-labelledby": id, "aria-current": isCurrent ? "true" : null},
    on: {click: event => { if (takesPress(event)) rounds.select(row.id); }}},
  el("header", {}, el(`h${level}`, {attrs: {id, tabindex: -1}, data: {key: `card:${row.id}`}},
    button(shown.label, event => { event.preventDefault(); ctx.quickDetails(row); }, {className: "link quick-title",
      data: {key: `quick:${row.id}`}, attrs: {"aria-haspopup": "dialog", title: "Quick details"}})), stateMark(row.disposition, decided(row, shown)), links(row, shown, ctx)),
  el("div", {className: "body"}, el("div", {className: "main"}, pictures, playhead(shown, layout),
    sounds.length ? el("ul", {className: "sounds"}, ...sounds.map(file => soundRow(row, file, ctx))) : null, textColumns(row), files(row, shown, ctx),
    !pictures && !row.originals.length && !row.texts.length ? note("No originals are available for this review target.", "warning") : null),
  notes.length ? el("div", {className: "notes"}, ...notes) : null), reviewControls(ctx, row, shown), examples(row, ctx));
}
