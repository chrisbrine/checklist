/* The place of the Needs You page: the view, the filter, the open request and the rows on the screen. A desktop app that has to build the page again gives it
 * back. It never holds the text of a search or of an answer. The next page trusts none of it: a part that is no such thing is left out. */
import {ui} from "./layout.js";
import {isIdentifier} from "./routes.js";

const noteBytes = 8_000, anchorCount = 3;
/** The page tells its place when it has rested for so many milliseconds. */
const restTime = 120;
const statuses = new Set(["open", "snoozed", "answered", "all"]);
const encoder = new TextEncoder();

function requestIn(value) { return isIdentifier(value?.project) && isIdentifier(value?.id) ? {project: value.project, id: value.id} : null; }

/** The usable parts of a note, or null. */
export function readPlace(text) {
  let note = null;
  try { note = encoder.encode(text).byteLength <= noteBytes ? JSON.parse(text) : null; } catch { return null; }
  if (typeof note !== "object" || note === null) return null;
  const {segment, status, project, request, isOpen, anchors} = note;
  return {
    segment: segment === "tickets" ? "tickets" : "requests", filter: {status: statuses.has(status) ? status : "open", project: isIdentifier(project) ? project : ""}, request: requestIn(request), isOpen: isOpen === true,
    anchors: (Array.isArray(anchors) ? anchors : []).slice(0, anchorCount).filter(one => typeof one?.item === "string" && Number.isFinite(one.top)),
  };
}

export class PlaceTeller {
  #rest = null;
  #told = null;

  constructor(page) { this.page = page; }

  /** What the page before this one told. */
  read() { return this.page.host.place === null ? null : readPlace(this.page.host.place); }

  #items() { return [...this.page.rows.querySelectorAll("li[data-item]")]; }
  get #top() { return this.page.rows.getBoundingClientRect().top; }

  /** Puts the first row that is still there where it stood. */
  restore(place) {
    if (this.page.host.can("place")) this.page.rows.addEventListener("scroll", this.tell, {passive: true});
    const items = new Map(this.#items().map(node => [node.dataset.item, node])), anchor = place?.anchors.find(({item}) => items.has(item));
    if (anchor) this.page.rows.scrollTop += items.get(anchor.item).getBoundingClientRect().top - this.#top - anchor.top;
  }

  /** The note is short enough whatever the IDs are: rows go first. */
  #note() {
    const {page} = this, {segment, filter, pane} = page, start = this.#top, rows = this.#items().map(node => ({item: node.dataset.item, box: node.getBoundingClientRect()}));
    const anchors = rows.filter(({box}) => box.bottom > start && box.height).slice(0, anchorCount).map(({item, box}) => ({item, top: Math.round(box.top - start)}));
    const note = {segment, status: filter.status, project: filter.project, request: pane.row && pane.request, isOpen: ui.shell.dataset.view === "detail"}, whole = JSON.stringify({...note, anchors});
    return encoder.encode(whole).byteLength <= noteBytes ? whole : JSON.stringify(note);
  }

  tell = () => {
    if (!this.page.host.can("place")) return;
    clearTimeout(this.#rest);
    this.#rest = setTimeout(() => {
      const place = this.#note();
      if (place === this.#told) return;
      this.#told = place;
      this.page.host.ask("place", {place}).catch(() => { this.#told = null; });
    }, restTime);
  };

  stop() {
    clearTimeout(this.#rest);
    this.#told = null;
    this.page.rows.removeEventListener("scroll", this.tell);
  }
}
