import {blankMedia, el} from "./dom.js";

/** The players of the sounds on the page. A refresh of the page keeps them, so nothing stops while the owner listens. One plays at a time. */
export class Sounds {
  #players = new Map();
  #drawn = new Set();

  player(item) {
    this.#drawn.add(item.key);
    const known = this.#players.get(item.key);
    if (known?.dataset.version === item.sha256) return known;
    if (known) this.#drop(item.key, known);
    if (!item.src) return el("span", {className: "small quiet", text: "This page cannot play this sound."});
    const player = el("audio", {attrs: {controls: true, preload: "none", src: item.src, "aria-label": item.label}, data: {version: item.sha256},
      on: {play: () => { for (const other of this.#players.values()) if (other !== player) other.pause(); }}});
    this.#players.set(item.key, player);
    return player;
  }

  /** Lets go of players that the last drawing did not use. */
  sweep() {
    for (const [key, player] of this.#players) if (!this.#drawn.has(key)) this.#drop(key, player);
    this.#drawn.clear();
  }

  #drop(key, player) {
    blankMedia(player);
    this.#players.delete(key);
  }

  clear() {
    for (const [key, player] of this.#players) this.#drop(key, player);
    this.#drawn.clear();
  }
}
