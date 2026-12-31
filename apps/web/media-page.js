/* The shared Media review page. Owner controls require a writable project. */
import {button, el, note, replace} from "./dom.js";
import {glyph} from "./glyphs.js";
import {announce, ui} from "./layout.js";
import {failureText} from "./loader.js";
import {ownerAllowed} from "./owner-actions.js";
import {followDecisions} from "./owner-media-desk.js";
import {reviewControls} from "./owner-media-card.js";
import {followPlayheads, restorePlayheads} from "./media-playback.js";
import {StillSight} from "./sight-stills.js";
import {decisionStrip} from "./owner-media-actions.js";
import {itemCard, quickDetails} from "./media-cards.js";
import {desktop, isDesktop} from "./media-host.js";
import {MediaKeys, keyList} from "./media-keys.js";
import {hasFilter} from "./media-options.js";
import {arrangement} from "./media-pieces.js";
import {originalItem} from "./media-view.js";
import {compassView, groupedRows, tableView} from "./media-views.js";
import {Popover} from "./popover.js";
import {PlaceKeeper, partOf} from "./place-keeper.js";
import {growGroups, notices, ribbon, roundFacts, roundFilters, roundTitle, roundTools} from "./round-head.js";
import {roundMenus} from "./round-menus.js";
import {Sight} from "./sight.js";
import {Sounds} from "./sounds.js";

/** Shown while the place before a dropped connection is looked for in a long round. */
const searchWords = "Looking for the place that you had open…";

export class MediaPage {
  sounds = new Sounds();
  stills = new StillSight();
  #end = null;
  #resizeRaf = null;
  #keysHelp = null;
  #quickItem = null;
  #entryTop = false;

  constructor(app) {
    this.app = app;
    this.rounds = app.rounds;
    app.rounds.page = this;
    this.menus = roundMenus(this);
    this.keys = new MediaKeys(this);
    this.quick = new Popover({name: "media-summary", label: "Quick details", announce}, () => quickDetails(this));
    this.place = new PlaceKeeper(this.rounds);
    this.sight = new Sight(this);
    this.width = 0;
  }

  /** Watches the room of the page: the ribbon has segments only while each one can be hit. */
  observe() {
    document.addEventListener("keydown", event => this.keys.press(event));
    for (const type of ["wheel", "touchmove", "pointerdown", "keydown"]) window.addEventListener(type, () => { this.#entryTop = false; }, {capture: true, passive: true});
    this.stills.observe();
    followPlayheads(ui.list);
    window.addEventListener("checklistChange", event => followDecisions(this.app, event.detail?.project));
    this.place.observe();
    this.sight.observe();
    const onResize = () => {
      this.#resizeRaf = null;
      if (!this.isShown) return;
      // Another layout scrolls another part. The current item stays in view then.
      if (this.place.isLost) this.rounds.landing = this.rounds.currentId;
      if (this.width !== ui.main.clientWidth) this.app.main.render("passive");
      this.#measure();
      this.sight.resized();
      this.#fitEntry();
    };
    window.addEventListener("resize", () => {
      if (this.#resizeRaf !== null) return;
      if (typeof window.requestAnimationFrame === "function") this.#resizeRaf = window.requestAnimationFrame(onResize);
      else onResize();
    });
    if (typeof IntersectionObserver !== "function") return;
    this.#end = new IntersectionObserver(seen => { if (seen.some(entry => entry.isIntersecting)) void this.rounds.more(); }, {rootMargin: "600px"});
  }

  get isShown() { return this.app.main.page?.kind === "rounds"; }
  /** Details stand in the place of the list, unless there is room for both. */
  get isCovered() { return !ui.list.getClientRects().length; }

  clear() {
    if (this.#resizeRaf !== null) { globalThis.cancelAnimationFrame?.(this.#resizeRaf); this.#resizeRaf = null; }
    this.#end?.disconnect();
    this.#entryTop = false;
    this.menus.clear();
    this.quick.clear();
    this.#quickItem = null;
    this.place.clear();
    this.stills.clear();
    this.sight.clear();
    this.sounds.clear();
    this.#keysHelp?.remove();
  }

  /** What every part of the page needs to draw an item. */
  context() {
    const {app, rounds} = this, {header} = rounds;
    return {app, rounds, header, layout: header.layout, core: app.core, deck: app.deck, media: app.media(rounds.project), selector: rounds.selector, sounds: this.sounds,
      level: rounds.options.group || rounds.options.subgroup ? 3 : 2, look: (...what) => this.look(...what), ticketLink: (task, key) => this.#ticketLink(task, key), playAll: () => this.playAll(),
      quickDetails: row => this.showQuick(row), openDetails: (row, trigger) => this.openDetails(row, trigger), openRound: trigger => this.openRound(trigger)};
  }

  #ticketLink(task, key = task?.id) {
    if (!task) return null;
    const {project} = this.rounds, view = {kind: "ticket", project, id: task.id, title: [task.key, task.title].filter(Boolean).join(" · ")};
    const open = event => {
      this.quick.close();
      if (desktop().can("open_ticket")) return void desktop().request("open_ticket", {project_id: project, task_id: task.id}).catch(() => this.#failed());
      void this.app.open(view, event.currentTarget);
    };
    return button(task.key ?? task.title ?? "Open ticket", open, {className: "link ticket-link", data: {key: `ticket-link:${key}`}, attrs: {title: task.title}});
  }

  showQuick(row) {
    const {rounds} = this;
    if (rounds.view !== "cards") return;
    rounds.select(row.id);
    const anchor = ui.list.querySelector(`[data-key="${CSS.escape(`quick:${row.id}`)}"]`);
    if (!anchor) return;
    this.#quickItem = row.id;
    this.quick.bind(anchor);
    this.quick.open();
  }

  /** The content of the page for the list pane. */
  view() {
    const {rounds} = this, title = roundTitle(rounds, this.menus);
    this.width = ui.main.clientWidth;
    this.place.look();
    ui.shell.dataset.backdrop = rounds.settings.backdrop;
    replace(ui.mainHeading, [title], {passive: true, announce, scroll: true});
    if (!rounds.header) {
      // A deleted round has no tools to keep, even if a control on it still had focus.
      if (ui.toolbar.contains(document.activeElement)) title.focus();
      ui.toolbar.replaceChildren();
      return {toolbar: decisionStrip(this.app, rounds), nodes: this.#empty(), next: null, status: ""};
    }
    if (rounds.isSearching) return {toolbar: this.#head(this.context()), nodes: [note(searchWords, "quiet"), this.#foot()], next: null, status: searchWords};
    const ctx = this.context();
    return {toolbar: this.#head(ctx),
      nodes: [...notices(rounds), ...this.#items(ctx), this.#tail(), this.#foot()], next: null, status: ""};
  }

  #head(ctx) {
    const {rounds} = this;
    return el("div", {className: "round-head"}, decisionStrip(this.app, rounds), roundFacts(rounds, ctx), roundTools(rounds, ctx, this.menus), roundFilters(rounds), ribbon(rounds, this.width));
  }

  #empty() {
    const {isGone} = this.rounds;
    return [...notices(this.rounds), el("div", {className: "empty"}, note(isGone ? "This round is no longer available." : "No review waits for your decision.")), this.#foot()];
  }

  #items(ctx) {
    const {rounds} = this, {summary} = rounds.header;
    if (rounds.view === "directions") return compassView(ctx).filter(Boolean);
    if (rounds.rows.length) return rounds.view === "list" ? tableView(ctx) : [this.#cards(ctx)];
    if (hasFilter(rounds.options)) {
      return [el("div", {className: "empty"}, note("No item matches this filter."), button("Show all", () => void rounds.setOptions({disposition: "", suggestions: "", hasNote: false}), {data: {key: "filter:none"}}))];
    }
    return [el("div", {className: "empty"}, note(summary.state === "draft" ? "Nothing to review yet. The agent is still adding files." : "This review has no items."))];
  }

  #cards(ctx) {
    const line = (words, count) => el("h2", {className: "group-line"}, el("span", {text: words.join(" › ")}), el("span", {className: "quiet", text: ` ${count}`}));
    return el("div", {className: "cards"}, ...groupedRows(ctx.rounds.rows, row => itemCard(row, ctx), line));
  }

  /** The end of a long list asks for its next page as soon as it comes near. */
  #tail() {
    const {list, isLoadingMore, moreError, view} = this.rounds;
    if (view === "directions" || !list?.next) return null;
    const more = button(moreError ? "Try again" : "Load more items", () => void this.rounds.more(), {data: {key: "items:more"}});
    const node = el("div", {className: "tail"}, moreError ? note(failureText(moreError), "warning") : null, isLoadingMore ? note("Loading more items…", "quiet") : more);
    this.#end?.disconnect();
    if (!moreError && !isLoadingMore) this.#end?.observe(node);
    return node;
  }

  /** Below the pictures a browser says calmly where decisions are made. On the desktop the app's own strip stands there. */
  #foot() {
    if (desktop().can("strip") || ownerAllowed(this.app, this.rounds.project)) return null;
    const words = `You can look at everything here. ${isDesktop() ? "Decisions are unavailable in this window." : "Decisions are signed in the Checklist desktop app."}`;
    return el("p", {className: "viewer"}, glyph("lock"), el("span", {text: words}));
  }

  /** After a drawing: brings the asked item into view once, and draws the open menus again. */
  placed() {
    const {place, rounds} = this;
    if (this.sight.closesDetails()) return;
    this.app.inspector?.refreshReview?.();
    this.stills.placed(rounds, ui.list);
    restorePlayheads(ui.list);
    growGroups(ui.toolbar, rounds);
    this.#measure();
    place.drawn();
    this.menus.refresh();
    if (rounds.view === "cards" && rounds.current?.id === this.#quickItem && !rounds.isSearching) this.quick.refresh();
    else this.quick.clear();
    this.sounds.sweep();
    if (rounds.returned) this.#comeBack(rounds.returned);
    if (rounds.landing) this.#land(rounds.landing);
    else place.stay();
    if (this.sight.isLeftBehind()) this.#land(rounds.currentId);
    rounds.propose();
    place.tell();
    this.sight.settled();
  }

  /** Brings the current take back onto the screen, from another place, from Details, or from a view that does not have it. */
  show() {
    const {app, rounds} = this;
    if (!rounds.header || !rounds.currentId) return;
    if (this.isCovered || app.detail.view) app.detail.close();
    if (!partOf(rounds.currentId, rounds.current?.target_id)) void rounds.show("cards");
    else rounds.select(rounds.currentId, {land: true});
  }

  /** After a dropped connection the screen stays where it was, and the choice of groups gets those back that the list alone does not show. */
  #comeBack({anchors, groups, part}) {
    this.#entryTop = false;
    this.rounds.returned = null;
    this.place.hold(anchors);
    void this.rounds.learnAllGroups(groups, part);
  }

  #land(landing) {
    const {place, rounds} = this;
    rounds.landing = null;
    place.release();
    this.sight.arrived();
    const part = landing === "top" ? null : ui.list.querySelector(`[data-item="${CSS.escape(landing)}"]`);
    this.#entryTop = landing === "top" && rounds.header?.layout.loops;
    if (part) part.scrollIntoView({block: rounds.view === "cards" ? "start" : "nearest"});
    else if (landing === "top") { this.#top(); this.#fitEntry(); }
  }

  /** At the smallest window, bring the first selected take fully above the strip on fresh entry without disturbing restored places. */
  #fitEntry() {
    const {rounds} = this;
    if (!this.#entryTop || rounds.view !== "cards" || !rounds.currentId) return;
    if (getComputedStyle(ui.toolbar.parentNode).position === "sticky") return;
    const card = ui.list.querySelector(`.card[data-item="${CSS.escape(rounds.currentId)}"]`), screen = card?.querySelector(".take-screen");
    if (!screen) return;
    const foot = ui.list.querySelector(".viewer")?.offsetHeight ?? 0;
    const limit = Math.min(ui.main.clientHeight || Infinity, window.innerHeight) - foot;
    const bottom = Math.max(screen.getBoundingClientRect().bottom, card.querySelector("figcaption")?.getBoundingClientRect().bottom ?? 0,
      card.querySelector(".take-toggle")?.getBoundingClientRect().bottom ?? 0);
    if (bottom > limit + 1 && card.getBoundingClientRect().top > 1) card.scrollIntoView({block: "start"});
  }

  #top() {
    ui.main.scrollTop = 0;
    window.scrollTo({top: 0});
  }

  /** Pictures shrink before their names leave the screen, so they need to know the height that is left for them. */
  #measure() {
    const head = ui.toolbar.parentNode.offsetHeight, foot = ui.list.querySelector(".viewer")?.offsetHeight ?? 0, {style} = ui.main;
    style.setProperty("--head", `${head}px`);
    style.setProperty("--room", `${Math.max(320, Math.min(ui.main.clientHeight, window.innerHeight) - head - foot)}px`);
  }

  playAll() {
    const {deck, main} = this.app;
    this.rounds.isGroupPaused = null;
    deck.pause(!deck.paused);
    main.render("passive");
  }

  /** A closer look at the files of an item, in the app when there is one, else in the page's own viewer. */
  look(row, shown, piece) {
    if (desktop().can("closer_look")) {
      const {project_id, round_id, target_id} = row;
      if (desktop().can("strip") && round_id === this.rounds.roundId) this.rounds.select(row.id);
      return void desktop().request("closer_look", {project_id, round_id, item_id: row.id, target_id, reference_id: piece?.target?.reference_id ?? null}).catch(error => this.#failed(error));
    }
    const ordered = [...shown.main, ...shown.others].filter(one => one.file).map(one => one.file), files = [...ordered, ...row.originals.filter(file => !ordered.includes(file))];
    const items = files.map(file => originalItem(row, file, this.rounds.selector)).filter(item => item.kind), at = files.filter(file => originalItem(row, file, this.rounds.selector).kind).findIndex(file => file.reference_id === piece?.target?.reference_id);
    if (items.length) {
      const actions = () => {
        const current = this.rounds.rows.find(item => item.id === row.id && item.round_id === row.round_id);
        if (!this.rounds.header || current?.target_id !== row.target_id || current?.revision !== row.revision) return null;
        return reviewControls(this.context(), current, shown);
      };
      return this.app.inspector.show(items, Math.max(0, at), document.activeElement, "single", actions);
    }
    return this.openDetails(row, null);
  }

  #failed() { this.app.notify("The Checklist app could not open this."); }

  openDetails(row, trigger) {
    this.sight.isOpening = true;
    this.rounds.select(row.id);
    this.sight.isOpening = false;
    const node = trigger ?? ui.list.querySelector(`[data-key="${CSS.escape(`item:${row.id}`)}"]`) ?? ui.mainHeading;
    void this.app.open({kind: "item", project: this.rounds.project, id: row.id, title: arrangement(this.app.core, row, this.rounds.header.layout).label, row}, node);
  }

  openRound(trigger) {
    const {summary} = this.rounds.header;
    void this.app.open({kind: "round", project: this.rounds.project, id: summary.id, title: summary.title}, trigger ?? ui.mainHeading);
  }

  /** The native sheets of the app. The page only says which one. */
  openSheet(sheet) {
    const {project, roundId, currentId} = this.rounds;
    this.menus.options.close();
    desktop().request("round_sheet", {sheet, project_id: project, round_id: roundId, item_id: currentId}).catch(error => this.#failed(error));
  }

  setSetting(change) {
    this.rounds.settings.set(change);
    this.app.main.render("passive");
  }

  /** The list of keys, for the reader who asks. */
  showKeys() {
    this.menus.options.close();
    this.#keysHelp?.remove();
    const close = button("Close", () => help.close(), {data: {key: "keys:close"}});
    const help = this.#keysHelp = el("dialog", {className: "keys-help", attrs: {"aria-labelledby": "keys-title"}, on: {close: () => help.remove()}}, el("h2", {text: "Keys", attrs: {id: "keys-title"}}), keyList(ownerAllowed(this.app, this.rounds.project)), close);
    document.body.append(help);
    help.showModal();
  }
}
