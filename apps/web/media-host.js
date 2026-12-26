/*
 * What a desktop app around this page can do (docs/server/shared-mac-web.md, "Cross-platform desktop host contract").
 * The app sets window.__checklistHost before the page starts. The page asks for capabilities and never for the name of a platform.
 * Every request is a proposal with plain IDs. No answer gives the page a right, a key or a decision.
 */
const contract = 1;

/** The native sheets for the administration of rounds, by the state of the round in which the service accepts each one. */
export const roundSheets = {
  draft: [["new_item", "New item…"], ["intake", "Intake…"], ["publish", "Publish…"], ["link_ticket", "Link ticket…"], ["cancel", "Cancel round…", "danger"]],
  open: [["group_decisions", "Group decisions…"], ["rework", "Create rework tickets…"], ["successor", "Create follow-up round…"],
    ["send_result", "Send result to ticket…"], ["link_ticket", "Link ticket…"], ["review_context", "Review context…"], ["close", "Close round…"],
    ["cancel", "Cancel round…", "danger"]],
  // The service refuses to send the result of a closed round. So the page shows the receipt there and never offers Send.
  closed: [["successor", "Create follow-up round…"], ["archive", "Archive…"], ["delete", "Delete…", "danger"]],
  canceled: [["archive", "Archive…"], ["delete", "Delete…", "danger"]],
  archived: [["delete", "Delete…", "danger"]],
};
export const generalSheets = [["new_round", "New round…"], ["review_types", "Review types…"]];

const kinds = new Set(["native_page", "round_sheet", "closer_look", "frames", "selection", "deselect", "place"]);

/** The app keeps no longer note about the place of the page. */
export const noteBytes = 8_000;
const isText = value => typeof value === "string" && value !== "";

/** A note that `PlaceKeeper` wrote, or null. The options are checked against the review type when its round is read. */
function readNote(text) {
  let note = null;
  try { note = JSON.parse(text); } catch { return null; }
  if (!isText(note?.round)) return null;
  const {round, item, view, options, setAside, group, anchors} = note;
  return {
    round, item: isText(item) ? item : null, view, options, setAside: typeof setAside === "object" ? setAside : null,
    group: [group?.key, group?.title, group?.item].every(isText) ? group : null,
    anchors: Array.isArray(anchors) ? anchors.filter(one => isText(one?.item) && Number.isFinite(one.top)) : [],
  };
}

class DesktopHost {
  #port;
  #can;

  constructor(port) {
    this.#port = port;
    this.#can = new Set(Array.isArray(port.capabilities) ? port.capabilities : []);
    this.modifier = port.modifier === "Ctrl" ? "Ctrl " : "⌘";
  }

  can(capability) { return this.#can.has(capability); }

  /** The place of the page before this one, when the app had to build the page again. */
  get place() { return this.can("place") ? readNote(this.#port.place) : null; }

  /** Ask the app for something. It rejects when the app cannot, and the page then stays as it is. */
  async request(kind, args) {
    if (!kinds.has(kind)) throw new Error("Unknown request to the Checklist app");
    return this.#port.request(kind, structuredClone(args));
  }
}

const browser = {modifier: "", place: null, can: () => false, request: async () => { throw new Error("The Checklist app is not here"); }};
let known = {port: null, host: browser};

/** The app around this page, or a stand-in that can do nothing. */
export function desktop(scope = globalThis.window) {
  const port = scope?.__checklistHost ?? null;
  if (port !== known.port) known = {port, host: port?.version === contract && typeof port.request === "function" ? new DesktopHost(port) : browser};
  return known.host;
}

/** Whether decisions are possible around this page. The page itself never has a control for one. */
export const isDesktop = () => ["strip", "round_sheets", "closer_look", "native_page"].some(name => desktop().can(name));

function scaled(value) {
  const scale = Math.round(Math.min(1.8, Math.max(0.8, Number(value) || 1)) * 10) / 10;
  document.documentElement.style.setProperty("--text-scale", scale);
  window.dispatchEvent(new Event("resize")); // The layout answers to the size of the text.
  return scale;
}

/** The few things that the app may ask of the page: to move, to play and to read again. None of them decides anything. */
export function offerPage(scope, {refresh, move, select, playAll}) {
  scope.__checklistPage = Object.freeze({version: contract, refresh, move, select, playAll, setTextScale: scaled});
  if (desktop(scope).can("chrome")) document.documentElement.dataset.chrome = "host";
}

/** The pictures of a clip that only the app can decode, as the shared player wants them. */
export async function hostFrames(target) {
  const {width, height, frames} = await desktop().request("frames", target);
  if (!Array.isArray(frames)) throw new TypeError("The app sent no pictures");
  return frames.map(frame => new ImageData(new Uint8ClampedArray(frame.buffer ?? frame, frame.byteOffset ?? 0, width * height * 4), width, height));
}
