/*
 * What a desktop app around this page can do (docs/server/shared-mac-web.md, "Cross-platform desktop host contract").
 * The app sets window.__checklistHost before the page starts. The page asks for capabilities and never for the name of a platform.
 * Every request is a proposal with plain IDs. No answer gives the page a right, a key or a decision.
 */
import {host as transport} from "./host.js";
import {readNote} from "./place-note.js";
import {invalidateLayoutCache, portCapabilities, resolveDesktopPort} from "./web-helpers.js";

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

const kinds = new Set(["open_ticket", "round_sheet", "closer_look", "frames", "selection", "deselect", "sight", "place", "media_intake_files", "media_still"]);

class DesktopHost {
  #port;
  #can;

  constructor(port) {
    this.#port = port;
    this.#can = portCapabilities(port);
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
  const port = resolveDesktopPort(scope, contract);
  if (port !== known.port) known = {port, host: port ? new DesktopHost(port) : browser};
  return known.host;
}

/** Whether decisions are possible around this page. The page itself never has a control for one. */
export const isDesktop = () => ["strip", "round_sheets", "closer_look", "open_ticket"].some(name => desktop().can(name));

function scaled(value) {
  const scale = Math.round(Math.min(1.8, Math.max(0.8, Number(value) || 1)) * 10) / 10;
  document.documentElement.style.setProperty("--text-scale", scale);
  invalidateLayoutCache();
  window.dispatchEvent(new Event("resize")); // The layout answers to the size of the text.
  return scale;
}

/** The few things that the app may ask of the page: to move, to play and to read again. None of them decides anything. */
export function offerPage(scope, {refresh, move, select, playAll}) {
  scope.__checklistPage = Object.freeze({version: contract, refresh, move, select, playAll, setTextScale: scaled});
  if (!desktop(scope).can("chrome")) return;
  const caps = transport().capabilities;
  const root = document.documentElement.dataset;
  root.chrome = caps?.chrome ?? "host";
  // Older page-only ports advertise host chrome and no actions, without a readOnly flag.
  const embedded = !caps || caps.readOnly || (caps.chrome === "host" && !caps.actions?.length);
  root.workspace = embedded ? "embedded" : "full";
}

/** The pictures of a clip that only the app can decode, as the shared player wants them. */
export async function hostFrames(target) {
  const {width, height, frames} = await desktop().request("frames", target);
  if (!Array.isArray(frames)) throw new TypeError("The app sent no pictures");
  return frames.map(frame => new ImageData(new Uint8ClampedArray(frame.buffer ?? frame, frame.byteOffset ?? 0, width * height * 4), width, height));
}
