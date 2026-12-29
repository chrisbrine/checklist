/* The other two views of a round: the compass of directions, and the table of all items. */
import {clockwise, compassPlaces, directionNames, factsOf} from "./direction-groups.js";
import {button, el, note} from "./dom.js";
import {adviceMark, choiceWord, glyph, stateMark} from "./glyphs.js";
import {takesPress} from "./media-cards.js";
import {arrangement, smallSlot} from "./media-pieces.js";

const groupKey = "directions";

/** A missing direction has no item ID, inspection or decision target. */
const emptyPlace = (code, group) => el("div", {className: "cell none", attrs: {role: "listitem"}, data: {place: code}},
  el("article", {className: "missing-direction", attrs: {"aria-label": [group.title, directionNames[code], "No take yet"].join(", ")}},
    el("strong", {text: directionNames[code]}), el("span", {text: "No take yet"})));

/** Several takes for one direction: the newest stands there, and small numbers lead to the others. */
function takeNumbers(code, takes, row, ctx) {
  if (takes.length < 2) return null;
  return el("span", {className: "take-numbers", attrs: {role: "group", "aria-label": `Takes for ${directionNames[code]}`}}, ...takes.map((take, at) => {
    const name = String(factsOf(take).take ?? takes.length - at);
    return button(name, () => ctx.rounds.pickTake(code, take.id), {data: {key: `take:${take.id}`}, attrs: {"aria-pressed": take === row ? "true" : "false", "aria-label": `Take ${name}, ${directionNames[code]}`}});
  }));
}

function directionCell(code, takes, ctx) {
  const {rounds, core, layout} = ctx, row = takes.find(take => take.id === rounds.currentId) ?? takes.find(take => take.id === rounds.pickedTakes.get(code)) ?? takes[0];
  const shown = arrangement(core, row, layout), piece = shown.main[0], isDim = rounds.compass.dim.has(row.id);
  const isCurrent = row.id === rounds.currentId;
  return el("div", {className: isDim ? "cell dim" : "cell", attrs: {role: "listitem"}, data: {place: code}},
    button("", () => rounds.select(row.id), {className: "cell-press", data: {key: `cell:${code}`, item: row.id, version: row.target_id}, attrs: {"aria-pressed": isCurrent ? "true" : "false", "aria-label": `${directionNames[code]}, ${shown.label}`}}),
    piece ? smallSlot(row, piece, ctx, {key: `cell:${code}`, name: shown.label, group: groupKey, rate: shown.rate}) : note("No file", "quiet"),
    el("div", {className: "line"}, el("span", {text: directionNames[code]}), takeNumbers(code, takes, row, ctx), stateMark(row.disposition)));
}

function hub({group, places}, ctx) {
  const {deck, rounds} = ctx, isPaused = rounds.isGroupPaused ?? deck.paused, words = isPaused ? "Play together" : "Pause together";
  return el("div", {className: "hub"}, el(`h${ctx.level}`, {text: group.title, attrs: {tabindex: -1}}), el("p", {className: "small quiet", text: `${places.size} of 8 directions`}),
    el("div", {className: "hub-tools"}, button(words, () => {
      rounds.isGroupPaused = !isPaused;
      deck.playGroup(groupKey, isPaused);
      rounds.app.main.render("passive");
    }, {className: "sign-button", data: {key: "directions:play", sign: isPaused ? "play" : "pause"}}),
    el("button", {className: "icon", attrs: {type: "button", "aria-label": "Load this group again", title: "Load this group again"}, data: {key: "directions:reload"}, on: {click: () => void rounds.reloadCompass()}}, glyph("refresh"))));
}

/** Eight directions around their group, each where it points. The reading order runs clockwise from North. */
export function compassView(ctx) {
  const {compass} = ctx.rounds;
  if (!compass) return [note("This round has no takes with directions yet.")];
  const cells = clockwise.map(code => (compass.places.has(code) ? directionCell(code, compass.places.get(code), ctx) : emptyPlace(code, compass.group)));
  for (const cell of cells) cell.style.setProperty("grid-area", areaOf(cell.dataset.place));
  return [el("div", {className: "compass", attrs: {role: "group", "aria-label": `Directions of ${compass.group.title}`}}, hub(compass, ctx), el("div", {className: "cells", attrs: {role: "list"}}, ...cells)),
    compass.others.length ? el("p", {className: "small quiet", text: `Without a known direction: ${compass.others.map(row => row.title).join(", ")}`}) : null];
}

function areaOf(code) {
  const at = compassPlaces.indexOf(code);
  return `${Math.floor(at / 3) + 1} / ${(at % 3) + 1}`;
}

const cellText = value => (value === undefined || value === null ? "" : value === true ? "Yes" : value === false ? "No" : String(value));
const sortedBy = (sort, key) => (sort === key ? "ascending" : sort === `-${key}` ? "descending" : null);

function headCell(text, key, ctx, className = null) {
  const {rounds} = ctx, order = sortedBy(rounds.options.sort, key), next = order === "ascending" ? `-${key}` : key;
  return el("th", {className, attrs: {scope: "col", "aria-sort": order ?? "none"}},
    button(text, () => void rounds.setOptions({sort: next}), {className: "sort", data: {key: `sort:${key}`, order: order ?? ""}}));
}

function noteOf({decision, review}) {
  const text = decision?.current && decision.note ? decision.note : review.suggestion?.note ?? "";
  return text ? el("span", {className: "one-line", text, attrs: {title: text}}) : null;
}

function tableRow(row, columns, ctx) {
  const {rounds, core, layout} = ctx, shown = arrangement(core, row, layout), facts = factsOf(row), piece = shown.main.find(one => one.file), advice = row.review.suggestion;
  const open = () => { rounds.select(row.id); return rounds.show("cards"); };
  return el("tr", {data: {item: row.id, version: row.target_id}, attrs: {"aria-selected": row.id === rounds.currentId ? "true" : "false"}, on: {click: event => { if (takesPress(event)) rounds.select(row.id); }, dblclick: open}},
    el("td", {className: "thumb"}, piece ? smallSlot(row, piece, ctx, {key: "thumb", name: shown.label, rate: shown.rate}) : null),
    el("td", {}, button(shown.label, open, {className: "link item-name", data: {key: `row:${row.id}`}})),
    el("td", {}, stateMark(row.disposition)),
    el("td", {className: "wide"}, advice ? adviceMark(choiceWord(advice.disposition)) : null), el("td", {className: "wide quiet"}, noteOf(row)),
    el("td", {className: "wide"}, ctx.ticketLink(row.task ?? rounds.header.summary.task)),
    ...columns.map(column => el("td", {className: "wide", text: cellText(facts[column.id])})));
}

/** The words of a group line: "Bram › Gather". */
const groupWords = row => row.group_path.map(({value}) => (cellText(value) || "Unspecified"));

/** The rows with a line above each new group, on two levels. */
export function groupedRows(rows, draw, line) {
  let last = [];
  return rows.flatMap(row => {
    const words = groupWords(row), isNew = words.some((word, at) => word !== last[at]);
    last = words;
    return isNew && words.length ? [line(words, row.group_path.at(-1).item_count), draw(row)] : [draw(row)];
  });
}

export function tableView(ctx) {
  const {rounds, header} = ctx, columns = rounds.options.columns.map(id => header.fields.find(field => field.id === id)).filter(Boolean), width = 6 + columns.length;
  const line = (words, count) => el("tr", {className: "group-line"}, el("th", {attrs: {colspan: width, scope: "colgroup"}}, el("span", {text: words.join(" › ")}), el("span", {className: "quiet", text: ` ${count}`})));
  return [el("div", {className: "table-frame"}, el("table", {attrs: {"aria-label": `Items of ${header.summary.title}`}},
    el("thead", {}, el("tr", {}, el("th", {attrs: {scope: "col"}}, el("span", {className: "visually-hidden", text: "Picture"})), headCell("Item", "title", ctx), el("th", {text: "State", attrs: {scope: "col"}}),
      ...["Suggested", "Note", "Ticket"].map(text => el("th", {className: "wide", text, attrs: {scope: "col"}})), ...columns.map(column => headCell(column.label, `field:${column.id}`, ctx, "wide")))),
    el("tbody", {}, ...groupedRows(rounds.rows, row => tableRow(row, columns, ctx), line))))];
}
