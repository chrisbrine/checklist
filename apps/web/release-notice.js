/* A browser tab can be older than the web site (CL-1026). It says so and offers to load itself again, and never does it by itself. Every release ends the sessions of all tabs, so a
 * tab notices it when it loses its session or begins another one, and at the latest when it cannot read an answer. The desktop app brings its own page, so there nothing asks. */
import {button, el} from "./dom.js";
import {host} from "./host.js";
import {announce} from "./layout.js";
import {isReleaseGone} from "./read.js";

/** A page that cannot read an answer asks about the release no more often than this. */
const pause = 60000;
const updated = "Checklist was updated. Reload this page to use the new version.";
const unsent = "Checklist was updated. Reloading loses the text that you have not sent yet. Send or copy it first.";

/** A field for words, other than a search. A form in memory can belong to something that is not open now. */
const written = 'textarea, input:not([type]), input[type="text"], [contenteditable="true"]';
const hasWords = value => (typeof value === "string" ? value.trim() !== "" : Object.values(value ?? {}).some(hasWords));
const hasText = forms => [...document.querySelectorAll(written)].some(field => !field.readOnly && hasWords(field.value ?? field.textContent)) || [...forms.values()].some(({draft}) => hasWords(draft));

export class ReleaseNotice {
  #askedAt = -Infinity;
  #words = null;

  /** `forms` are the drafts of this page, and `place` is where the notice stands. */
  constructor(forms, place, reload = () => window.location.reload()) { Object.assign(this, {forms, place, reload}); }

  get isShown() { return this.#words !== null; }

  /** Asks whether the site has other files now than those of this page. `isSure`: something else than a failed read says that it can be so. */
  async look(isSure = false) {
    if (host().kind !== "web" || this.isShown || (!isSure && Date.now() - this.#askedAt < pause)) return this.isShown;
    this.#askedAt = Date.now();
    if (await isReleaseGone().catch(() => false) && !this.isShown) this.#show();
    return this.isShown;
  }

  #show() {
    this.#words = el("p", {text: updated});
    this.place.append(el("div", {className: "notice release-notice"}, this.#words, button("Reload", event => this.#press(event.currentTarget), {data: {key: "release:reload"}})));
    announce(updated);
  }

  /** The first press with unsent text only says what it would cost. */
  #press(pressed) {
    if (this.#words.textContent === unsent || !hasText(this.forms)) return this.reload();
    this.#words.textContent = unsent;
    pressed.textContent = "Reload anyway";
    announce(unsent);
  }
}
