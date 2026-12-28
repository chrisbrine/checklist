import {el, replace} from "./dom.js";

/**
 * A choice or settings beside a button. The platform closes it on Escape and on a press outside, gives the focus back, and tells
 * screen readers whether it is open. It stands outside the page's lists, so a refresh of the page never closes it.
 */
export class Popover {
  #element = null;
  #anchor = null;

  /** `build()` gives the content each time it opens or changes. `edge` is the side of the button that it lines up with. */
  constructor({name, label, edge = "left", announce}, build) {
    Object.assign(this, {name, label, edge, announce, build});
  }

  get isOpen() { return Boolean(this.#element?.matches(":popover-open")); }

  #made() {
    if (this.#element) return this.#element;
    this.#element = el("div", {className: `pop ${this.name}`, attrs: {popover: "auto", role: "dialog", "aria-label": this.label}});
    this.#element.addEventListener("beforetoggle", ({newState}) => { if (newState === "open") this.#fill(); });
    this.#element.addEventListener("toggle", ({newState}) => { if (newState === "closed") this.#element.replaceChildren(); });
    document.body.append(this.#element);
    return this.#element;
  }

  /** Makes a button of the page open and close this popover. The page draws its buttons again and again, so the last one counts. */
  bind(button) {
    this.#anchor = button;
    if ("popoverTargetElement" in button) button.popoverTargetElement = this.#made();
    button.setAttribute("aria-haspopup", "dialog");
    return button;
  }

  #fill() {
    const {left, right, bottom} = this.#anchor.getBoundingClientRect(), {style} = this.#element;
    style.setProperty("--top", `${Math.round(bottom + 6)}px`);
    style.setProperty("--side", `${Math.round(this.edge === "left" ? left : document.documentElement.clientWidth - right)}px`);
    this.#element.replaceChildren(...[this.build()].flat().filter(Boolean));
  }

  /** Draws the open content again and keeps the focus and the place in it. */
  refresh() {
    if (!this.isOpen) return;
    const top = this.#element.scrollTop;
    replace(this.#element, [this.build()].flat(), {passive: true, announce: this.announce, scroll: true});
    this.#element.scrollTop = top;
  }

  open() { if (this.#anchor?.isConnected && !this.isOpen) this.#made().showPopover({source: this.#anchor}); }
  close() { if (this.isOpen) this.#element.hidePopover(); }

  /** Nothing of a review stays in the document when the access ends. */
  clear() {
    this.close();
    this.#element?.replaceChildren();
    this.#anchor = null;
  }
}

/** One line of a menu: an optional sign, its words, and something quiet at the end. */
export function menuRow({key, sign = null, title, detail = null, end = null, isOn = false, isDanger = false, isFirst = false}, onClick) {
  return el("button", {
    className: isDanger ? "menu-row danger" : "menu-row", data: {key},
    attrs: {type: "button", "aria-current": isOn ? "true" : null, autofocus: isFirst || isOn}, on: {click: onClick},
  }, sign, el("span", {className: "menu-text"}, el("span", {text: title}), detail ? el("span", {className: "micro quiet", text: detail}) : null),
  end === null ? null : el("span", {className: "end"}, ...[end].flat()));
}

export const menuHead = text => el("h3", {text});
