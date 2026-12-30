import {Rounds as ReviewRounds} from "./rounds.js";
import {followDecisions} from "./owner-media-desk.js";

function simple(header) {
  return header && !header.layout.loops && (["image_compare", "video_compare"].includes(header.layout.kind)
    || header.layout.kind === "generic" && header.slots.some(slot => slot.kind === "image"));
}

// Keep the first waiting item selected while opening a picture review at
// the beginning. An alert or a restored position always takes precedence.
export class Rounds extends ReviewRounds {
  begin(visit) {
    super.begin(visit);
    this.startAtTop = !visit?.item && !visit?.place;
  }

  async load(signal, mode) {
    const loaded = await super.load(signal, mode);
    if (signal.aborted) return loaded;
    if (this.startAtTop && !this.visit && simple(this.header) && this.view === "cards") this.landing = "top";
    if (!this.visit) this.startAtTop = false;
    followDecisions(this.app, this.project);
    return loaded;
  }
}
