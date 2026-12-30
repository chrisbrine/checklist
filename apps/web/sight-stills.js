/* Visibility is a proposal. Only the native host can verify the original,
 * its window, the uninterrupted one-second dwell and the inspection fence. */
import {desktop} from "./media-host.js";
import {originalItem} from "./media-view.js";

function tell(still, state) {
  if (still.state === state) return;
  still.state = state;
  void desktop().request("media_still", {...still.target, state}).catch(() => {});
}

function update(still) {
  const {image} = still;
  const loaded = image.isConnected && image.complete && image.naturalWidth && image.getClientRects().length;
  const visible = loaded && still.whole && !document.hidden && !document.querySelector("dialog[open]");
  if (visible || still.state) tell(still, visible ? "shown" : "away");
}

export class StillSight {
  #seen = new Map();
  #observer;

  observe() {
    if (!desktop().can("media_still") || typeof IntersectionObserver !== "function") return;
    this.#observer = new IntersectionObserver(entries => {
      for (const entry of entries) {
        const still = this.#seen.get(entry.target);
        if (!still) continue;
        still.whole = entry.isIntersecting && entry.intersectionRatio >= 0.999;
        update(still);
      }
    }, {threshold: [0, 0.999, 1]});
    const refresh = () => this.#seen.forEach(update);
    document.addEventListener("visibilitychange", refresh);
    document.addEventListener("load", event => {
      if (event.target.tagName === "IMG" && this.list) this.placed(this.rounds, this.list);
      refresh();
    }, true);
    const dialogs = new MutationObserver(refresh);
    dialogs.observe(document.body, {subtree: true, attributes: true, attributeFilter: ["open"]});
    window.addEventListener("pagehide", () => this.clear());
  }

  placed(rounds, list) {
    if (!this.#observer) return;
    this.list = list;
    this.rounds = rounds;
    const current = new Set();
    const rows = new Map(rounds.rows.map(row => [row.id, row]));
    for (const image of list.querySelectorAll(".card .main .take-stage img")) {
      const row = rows.get(image.closest(".card").dataset.item);
      const match = row?.originals.find(file => {
        const src = originalItem(row, file, rounds.selector).src;
        return src && new URL(src, document.baseURI).href === image.currentSrc;
      });
      if (!match) continue;
      current.add(image);
      this.#watch(image, row, match);
    }
    for (const image of this.#seen.keys()) if (!current.has(image)) this.#remove(image);
  }

  #watch(image, row, file) {
    const {project_id, round_id, target_id, revision} = row;
    const {reference_id, version, sha256} = file;
    const target = {project_id, round_id, item_id: row.id, target_id, revision, reference_id, version, sha256};
    const known = this.#seen.get(image);
    if (known && JSON.stringify(known.target) === JSON.stringify(target)) return;
    if (known) this.#remove(image);
    this.#seen.set(image, {image, target});
    this.#observer.observe(image);
  }

  #remove(image) {
    const still = this.#seen.get(image);
    if (still.state === "shown") tell(still, "away");
    this.#observer.unobserve(image);
    this.#seen.delete(image);
  }

  clear() {
    this.list = this.rounds = null;
    for (const image of this.#seen.keys()) this.#remove(image);
  }
}
