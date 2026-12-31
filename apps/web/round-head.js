/* The head of a round: its name, its views, its filters with their counts, and one segment for each item along the lower edge. */
import {button, el} from "./dom.js";
import {glyph, states} from "./glyphs.js";
import {day} from "./media-cards.js";
import {ticketCount} from "./media-details.js";

const roundStates = {draft: "Draft", open: "Open", closed: "Closed", canceled: "Canceled", archived: "Archived"};
const viewNames = {cards: "Cards", directions: "Directions", list: "List"};
/** A target of a finger or a pointer needs this much room (WCAG 2.5.8). */
const minSegment = 24;

const decidedCount = counts => Number(counts.total) - Number(counts.pending) - Number(counts.stale);

/** The name of the round opens the list of rounds. */
export function roundTitle({header}, menus) {
  const name = el("button", {className: "round-name", attrs: {type: "button", title: header ? `${header.summary.title} · Choose a round (R)` : "Choose a round (R)"}, data: {key: "round:choose"}},
    el("span", {text: header ? header.summary.title : "Choose a round"}), glyph("down"));
  return menus.rounds.bind(name);
}

export function roundFacts(rounds, ctx) {
  const {header, counts} = rounds, {summary, result} = header, isSent = result.sent_at && summary.state !== "open";
  const parts = [el("span", {text: roundStates[summary.state]}), counts ? el("span", {text: `${decidedCount(counts)} of ${counts.total} decided`}) : null,
    ctx.ticketLink(summary.task), isSent ? el("span", {text: `Result sent ${day(result.sent_at)}${Number(result.ticket_count) ? ` · ${ticketCount(result)}` : ""}`}) : null,
    button("About", event => ctx.openRound(event.currentTarget), {className: "link", data: {key: "round:about"}, attrs: {"aria-label": `About ${summary.title}`}})];
  return el("div", {className: "round-facts"}, ...parts);
}

export function roundTools(rounds, ctx, menus) {
  const {deck} = ctx, shown = Object.keys(viewNames).filter(name => name !== "directions" || rounds.hasDirections);
  const segments = el("div", {className: "segments", attrs: {role: "group", "aria-label": "View"}}, ...shown.map(name =>
    button(viewNames[name], () => void rounds.show(name), {data: {key: `view:${name}`}, attrs: {"aria-pressed": rounds.view === name ? "true" : "false"}})));
  const play = !rounds.header.layout.loops ? null : button(deck.paused ? "Play all takes" : "Pause all takes", () => ctx.playAll(),
    {className: "quiet-button sign-button play-all", data: {key: "takes:pause", sign: deck.paused ? "play" : "pause"}, attrs: {title: "Play or pause every take (P)"}});
  const options = el("button", {className: "quiet-button", attrs: {type: "button", "aria-label": "Options", title: "Options (O)"}, data: {key: "round:options"}}, glyph("more"), el("span", {className: "wide", text: "Options"}));
  return el("div", {className: "round-tools"}, segments, play, menus.options.bind(options));
}

function pill(disposition, count, rounds) {
  const isOn = rounds.options.disposition === disposition, {word, sign} = states[disposition] ?? {word: "All"};
  const node = el("button", {className: `pill${count === "0" && !isOn ? " unused" : ""}`, data: {key: `filter:${disposition || "all"}`}, attrs: {type: "button", "aria-pressed": isOn ? "true" : "false"},
    on: {click: () => void rounds.setOptions({disposition: isOn ? "" : disposition})}});
  node.append(...[sign ? el("span", {className: sign}, glyph(sign)) : null, el("span", {text: word}), el("b", {text: count})].filter(Boolean));
  return node;
}

/** One press for each state, with its count over the whole round. Two states show only when something is in them. */
export function roundFilters(rounds) {
  const {counts} = rounds;
  if (!counts) return null;
  const usual = ["pending", "accepted", "changes_requested", "needs_look"], rare = ["stale", "excluded"].filter(name => counts[name] !== "0" || rounds.options.disposition === name);
  return el("div", {className: "round-filters", attrs: {role: "group", "aria-label": "Show"}}, pill("", counts.total, rounds),
    ...[...usual, ...rare].map(name => pill(name, counts[name], rounds)), groupChoice(rounds));
}

const chosenGroup = ({view, compassGroup, group}) => (view === "directions" ? compassGroup : group)?.key ?? "";
const groupOption = ({key, title}, chosen) => el("option", {text: title, attrs: {value: key, selected: key === chosen}});

/** The choice of direction groups. The owner can open it while the page still looks through a long round for more of them. */
function groupChoice(rounds) {
  const {view, catalog} = rounds, chosen = chosenGroup(rounds), learn = () => void rounds.learnAllGroups();
  if (!rounds.hasDirections || !catalog.size) return null;
  return el("select", {className: "pick", attrs: {"aria-label": "Character and action"}, data: {key: "round:group"}, on: {
    focus: learn, pointerdown: learn, change: event => void rounds.chooseGroup(event.currentTarget.value), blur: event => sortGroups(event.currentTarget, rounds)}},
  view === "directions" ? null : groupOption({key: "", title: "Current list"}, chosen), ...[...catalog.values()].map(group => groupOption(group, chosen)));
}

/**
 * While the toolbar has the focus it is not drawn again, so the choice of groups grows where it stands. New groups come to its end, because an open menu of the
 * system knows its lines by their number.
 */
export function growGroups(toolbar, rounds) {
  const filters = toolbar.querySelector(".round-filters"), pick = filters?.querySelector("[data-key='round:group']");
  if (!pick) return void filters?.append(...[groupChoice(rounds)].filter(Boolean));
  const known = new Set([...pick.options].map(({value}) => value));
  pick.append(...[...rounds.catalog.values()].filter(({key}) => !known.has(key)).map(group => groupOption(group)));
}

/** When the focus leaves, all groups go to their places in the order of the round. */
function sortGroups(pick, rounds) {
  const known = new Map([...pick.options].map(option => [option.value, option]));
  pick.append(...[...rounds.catalog.values()].map(group => known.get(group.key) ?? groupOption(group)));
  pick.value = chosenGroup(rounds);
}

const segmentWords = (mark, at, total) => `${at + 1} of ${total}: ${mark.title}, ${states[mark.disposition].word}`;

/** Arrow keys move inside the row of segments, which has one Tab stop. */
function arrows(event) {
  const step = {ArrowRight: 1, ArrowLeft: -1}[event.key], all = [...event.currentTarget.children], next = all[all.indexOf(event.target) + step];
  if (!step || !next) return;
  event.preventDefault();
  event.stopPropagation();
  next.focus();
}

/**
 * The lower edge of the head is the round itself: progress, map and shortcut. With little room for each segment it is one single
 * control, because nobody can hit a sliver. A round of more than 200 items has no marks and shows bands by its counts.
 */
export function ribbon(rounds, width) {
  const {marks, counts, currentId} = rounds;
  if (!counts || counts.total === "0") return null;
  const isWide = marks.length > 0 && width / marks.length >= minSegment, now = Math.max(0, marks.findIndex(mark => mark.id === currentId));
  if (isWide) {
    return el("div", {className: "ribbon", attrs: {role: "toolbar", "aria-label": "Items of this round"}, on: {keydown: arrows}}, ...marks.map((mark, at) =>
      el("button", {className: states[mark.disposition].sign, data: {key: `mark:${mark.id}`}, attrs: {type: "button", tabindex: at === now ? 0 : -1, "aria-current": mark.id === currentId ? "true" : null,
        "aria-label": segmentWords(mark, at, marks.length), title: mark.title}, on: {click: () => void rounds.jump(mark.id)}})));
  }
  const parts = marks.length ? marks.map(mark => [mark.disposition, 1, mark.id === currentId]) : Object.entries(states).map(([name, {count}]) => [name, Number(counts[count]), false]).filter(([, count]) => count);
  return el("button", {className: "ribbon single", data: {key: "ribbon"}, attrs: {type: "button", "aria-label": `Items of this round, ${decidedCount(counts)} of ${counts.total} decided`, title: "Open the list"},
    on: {click: () => void rounds.show("list")}}, ...parts.map(([disposition, share, isCurrent]) => {
    const part = el("span", {className: states[disposition].sign, data: isCurrent ? {current: "true"} : {}});
    part.style.setProperty("--share", share);
    return part;
  }));
}

/** What a reader has to know about the round before its items. Each notice has its action. */
export function notices(rounds) {
  const {notice, setAside, header} = rounds, line = (text, ...actions) => el("div", {className: "notice"}, el("p", {text}), ...actions);
  return [notice ? line(notice.text, button("Close", () => rounds.dismissNotice(), {className: "link", data: {key: "notice:close"}})) : null,
    setAside ? line("Your saved filter hides this item, so every item is shown for now.", button("Use saved filter", () => void rounds.useSavedFilter(), {className: "link", data: {key: "filter:saved"}})) : null,
    header?.context_changed ? line("The round’s context changed. An agent must update the round first.") : null,
    rounds.isHistory ? line("This review type is retired. Its rounds are history: everything can be read, and nothing can be changed.") : null].filter(Boolean);
}
