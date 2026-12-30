/* What the Needs You page may ask of a desktop app around it (docs/server/shared-needs-you.md, "What the page may ask"). The table below is all of it. Every
 * value is a text, every answer is one of plain texts, and none of the requests signs, sends, snoozes, cancels or counts a look. The app checks each one
 * against the replies that it gave to this page.
 *
 * `presentation` is what the app answers to `request_selection`. Each later request about that request carries it, and the app refuses an old one.
 * `draft_edit`: `field_id` is the ID of a question, and `seen` the newest version of this field that the page took. `value` is the text of a text question, or the
 * words beside a file question. For a question with options it is the part that changed, as JSON: {"option_ids": [...]}, or {"custom_text": "..."} for an own answer.
 * The app answers {version, state, reason}: `held`, `saved` or `unsaved`, and `full` or `disk` as the reason. When a field has two texts, an edit that has seen the
 * newest version and equals one of them settles it.
 * `files_seen` is `seen` of the list of files, and `file` the place of a file in `items` below, from 0. Without `file`, `choose_file` opens the panel of the app. `relink_file` finds a kept local file or folder again.
 * `look` and `compare`: `list` is `target`, `submitted`, `earlier_request` or `earlier_review`, and `file` is the place of the file in that list, from 0.
 *
 * What the app tells through `draft`, and also as `draft` in its answer to `request_selection`, there as JSON:
 * {presentation, fields: {ID: {value, version, second, state, reason}}, files: {ID: {seen, items: [{name, size, state, local?, kind?}]}}, drafts: [{project_id, request_id}]}.
 * `value` is a text or {selections, text}, `second` the other text of a conflict or null, and `state` of a file `added`, `checking`, `unsure`, `beside` or `earlier`.
 * `drafts` names every request with saved text. */
import {host} from "./host.js";
import {offerPage} from "./media-host.js";
import {portCapabilities, resolveDesktopPort} from "./web-helpers.js";

const contract = 1;
const kinds = {
  request_selection: ["project_id", "request_id", "revision", "form_revision"], deselect: [], draft_edit: ["presentation", "field_id", "seen", "value"],
  choose_file: ["presentation", "field_id", "files_seen", "file"], remove_file: ["presentation", "field_id", "files_seen", "file"], check_file: ["presentation", "field_id", "files_seen", "file"], relink_file: ["presentation", "field_id", "files_seen", "file"],
  look: ["presentation", "list", "file"], compare: ["presentation", "list", "file"], open_ticket: ["project_id", "task_id"], open_project: ["project_id"], native_sheet: ["sheet"], place: ["place"],
};

/** The app around this page, or in a browser nothing. */
export class PageHost {
  #port;
  #can;
  #previous = null;
  #offered = null;
  #scope = null;

  constructor(scope = globalThis.window) {
    this.#port = resolveDesktopPort(scope, contract);
    this.#can = portCapabilities(this.#port);
  }

  /** The app shows the open request on a strip of its own, and the owner answers there. */
  get hasStrip() { return host().capabilities?.chrome !== "app" && this.can("request_selection"); }
  /** The place of the page before this one, when the app had to build the page again. */
  get place() { return this.can("place") && typeof this.#port.place === "string" ? this.#port.place : null; }

  can(capability) { return this.#can.has(capability); }

  /** Hands a request to the app before this returns. The promise brings the answer, or fails when the app refuses. */
  ask(kind, given = {}) {
    if (!Object.hasOwn(kinds, kind) || !this.can(kind)) return Promise.reject(new Error("The Checklist app does not offer this"));
    const fields = Object.fromEntries(kinds[kind].filter(name => given[name] !== undefined).map(name => [name, String(given[name])]));
    try { return Promise.resolve(this.#port.request(kind, fields)); } catch (error) { return Promise.reject(error); }
  }

  /** The few things that the app may ask of the page, and the draft that it tells. None of them decides anything. */
  offer({refresh, move, select, find, showField, draft}, scope = globalThis.window) {
    if (!this.#port) return;
    if (scope.__checklistPage && scope.__checklistPage !== this.#offered) this.#previous = scope.__checklistPage;
    this.#scope = scope;
    offerPage(scope, {refresh, move, select});
    const {setTextScale, version} = scope.__checklistPage;
    this.#offered = Object.freeze({version, refresh, move, select, find, show_field: showField, draft, setTextScale});
    scope.__checklistPage = this.#offered;
  }

  /** Restore the previous desktop command surface when leaving Needs You in a shared workspace. */
  restore(scope = this.#scope ?? globalThis.window) {
    if (this.#previous && scope?.__checklistPage === this.#offered) scope.__checklistPage = this.#previous;
    this.#previous = this.#offered = this.#scope = null;
  }
}
