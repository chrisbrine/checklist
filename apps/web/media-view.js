/* Milestone 3 media: verified same-origin thumbnails, downloads, project icons and the media inspector. */
import {blankMedia, button, el, facts, released, releaseMedia} from "./dom.js";
import {mediaPaths} from "./routes.js";

const inlineTypes = {
  image: ["image/png", "image/jpeg", "image/webp"],
  video: ["video/mp4", "video/webm"],
  audio: ["audio/mpeg", "audio/ogg", "audio/wav", "audio/x-wav"],
};
const extensionTypes = {
  png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", webp: "image/webp", mp4: "video/mp4", webm: "video/webm",
  mp3: "audio/mpeg", ogg: "audio/ogg", oga: "audio/ogg", wav: "audio/wav",
};
const kindLabels = {image: "Image", video: "Video", audio: "Audio"};

export const unavailableText = "Media preview unavailable or not granted for this project.";

/** The inline destination for an exact MIME type, or null when the bytes may only download. */
export function inlineKind(mime) {
  return Object.keys(inlineTypes).find(kind => inlineTypes[kind].includes(mime)) ?? null;
}

/** A MIME type inferred from a file name for media originals, whose rows carry no type. */
export function typeFromName(name) {
  const extension = /\.([A-Za-z0-9]{2,5})$/.exec(typeof name === "string" ? name : "")?.[1].toLowerCase();
  return Object.hasOwn(extensionTypes, extension ?? "") ? extensionTypes[extension] : null;
}

function attempt(build) {
  try {
    return build();
  } catch {
    return null;
  }
}

/** One display item. `build(download)` makes the exact original path; `thumb()` an optional preview path. */
function mediaItem(meta, build, thumb) {
  const src = attempt(() => build(false));
  const kind = src ? inlineKind(meta.mime) : null;
  const image = kind === "image" ? (thumb && attempt(thumb)) || src : null;
  return {...meta, kind, src: kind ? src : null, thumb: image, download: src ? attempt(() => build(true)) : null};
}

/** A ticket attachment; the thumbnail uses its exact preview when one is available. */
export function attachmentItem(row, selector) {
  const target = {selector, ticket: row.task_id, attachment: row.id};
  const preview = row.preview_available && row.preview
    ? () => mediaPaths.attachment({...target, representation: "preview", version: row.preview.version, sha256: row.preview.sha256})
    : null;
  return mediaItem(
    {key: `attachment:${row.project_id}:${row.id}`, label: row.display_name, mime: row.media_type, size: null,
      version: row.version, sha256: row.sha256},
    download => mediaPaths.attachment({...target, representation: "original", version: row.version, sha256: row.sha256}, download),
    preview);
}

/** A Media review original for one review target. */
export function originalItem(summary, original, selector) {
  const target = {selector, round: summary.round_id, item: summary.id, target: summary.target_id,
    reference: original.reference_id, version: original.version, sha256: original.sha256};
  return mediaItem(
    {key: `original:${summary.project_id}:${summary.id}:${original.reference_id}`, label: original.filename,
      mime: typeFromName(original.filename), size: original.size, version: original.version, sha256: original.sha256},
    download => mediaPaths.original(target, download));
}

/** Whether a file is a video or a picture by its name, also in a format that browsers do not show. */
function pictureKind(file) {
  if (file.kind) return file.kind === "audio" ? null : file.kind;
  if (/\.(mov|m4v|avi|mkv|mpe?g)$/i.test(file.label ?? "")) return "video";
  return /\.(gif|heic|heif|tiff?|bmp|avif)$/i.test(file.label ?? "") ? "image" : null;
}

/** Why the page has no picture of a file. */
function reason(file) {
  if (["video", "image"].includes(file.kind)) return null;
  return file.kind === "audio" ? "A sound has no picture. Open the details to listen to it."
    : "This browser does not show files of this format. Download it, or look at it in the Mac app.";
}

/** Whether an item has only still pictures. */
export const isStill = row => Boolean(row.originals?.length) && row.originals.every(file => pictureKind({kind: inlineKind(typeFromName(file.filename)), label: file.filename}) === "image");

/** A file name of two or more plain words, such as "Painted theater.png", without its ending. */
function plainName(file) {
  const name = (file.label ?? "").replace(/\.[^.]*$/, "").normalize("NFC");
  return pictureKind(file) === "image" && name.includes(" ") && /^[\p{L} ]{1,40}$/u.test(name) ? name : null;
}

/** The files with the names of their candidates, by the rule of the Mac app (TakeKind.names): the file name when plain words tell all of them apart, else a number. */
function withNames(files, count) {
  const takes = files.filter(file => !file.reference).sort((a, b) => (a.candidate ?? 0) - (b.candidate ?? 0)), names = takes.map(plainName);
  const isClear = takes.length === count && takes.every((file, at) => file.candidate === at + 1 && names[at]) && new Set(names.map(name => name.toLowerCase())).size === count;
  return files.map(file => ({...file, name: !file.candidate ? "" : isClear ? names[file.candidate - 1] : `Candidate ${file.candidate}`}));
}

/**
 * The pictures of a waiting take, by the rule of the Mac card (TakeArrangement): its takes, then one comparison piece beside them.
 * That is the first video reference, else the first picture, in the order of the layout. Otherwise the server's order
 * counts, which is the same for both. Both clients run the cases of apps/macos/Tests/Shared/take-pieces.json.
 * What the page cannot draw gives its `reason` in its place: the take itself, so that nobody takes the earlier take for the new one,
 * and an earlier take in another format, so that the new one does not look as if there was nothing to compare.
 * Any other file without a picture, such as the sound of a clip, takes no place. When the layout does not name the slot of the take,
 * a file has a place without a picture only when nothing else of its candidate can be drawn.
 * The server lists candidates by their ID. By name, the same choices of still pictures stand in the same order on every card.
 * An older server names no references. Then the files stand there under their own names.
 */
export function takePieces(row, selector) {
  let files = (row.originals ?? []).map(original => {
    const file = originalItem(row, original, selector);
    return {...file, candidate: original.candidate, reference: original.reference, own: original.take ?? null, reason: reason(file)};
  });
  if (!row.review) {
    const drawn = files.filter(file => !file.reason), named = [...drawn.filter(file => file.kind === "video"), ...drawn.filter(file => file.kind === "image")];
    const main = [...named.slice(0, 2), ...files.filter(file => file.reason)].map(file => ({file, label: file.label}));
    return {main, others: named.slice(2), rest: []};
  }
  files = withNames(files, row.review.candidates ?? Math.max(0, ...files.map(file => file.candidate ?? 0))).sort((a, b) => (isStill(row) && a.name !== b.name ? (a.name < b.name ? -1 : 1) : 0));
  // One file can stand in the slot of the take and in that of a reference. It is the take when no other file is.
  if (!files.some(file => file.own && !file.reference)) files = files.map(file => (file.own ? {...file, reference: null} : file));
  const references = files.filter(file => file.reference && pictureKind(file)).sort((a, b) => a.reference.place - b.reference.place);
  const compared = references.find(file => pictureKind(file) === "video") ?? references[0], shown = files.filter(file => !file.reference && !file.reason);
  const hasPlace = file => !file.reason || (file.own ?? !shown.some(other => other.candidate === file.candidate));
  const takes = files.filter(file => !file.reference && hasPlace(file));
  const main = takes.map(file => ({file, label: file.name || (compared ? "New take" : "Take")}));
  if (compared) main.push({file: compared, label: compared.reference.label});
  return {main, others: references.filter(file => file !== compared), rest: files.filter(file => !takes.includes(file) && !references.includes(file))};
}

/** Plain metadata for one item; the digest is shown in full. */
export function mediaFacts(item) {
  return facts([["Name", item.label], ["Type", item.mime ?? "Unknown type"], ["Size", item.size ? `${item.size} bytes` : null],
    ["Version", item.version], ["SHA-256", item.sha256]]);
}

/** A verified download in a new browsing context so a refused download never unloads this page. */
export function downloadLink(item) {
  if (!item.download) return null;
  return el("a", {className: "download", text: "Download", attrs: {
    href: item.download, target: "_blank", rel: "noopener noreferrer", "aria-label": `Download ${item.label}`,
  }});
}

function unavailable(item) {
  return el("div", {className: "warning media-error", attrs: {role: "status"}}, el("p", {text: unavailableText}), downloadLink(item));
}

function initial(name) {
  return el("span", {className: "project-icon fallback", text: [...String(name ?? "").trim()][0]?.toUpperCase() ?? "?",
    attrs: {"aria-hidden": "true"}});
}

/** A project icon from exact project metadata, falling back to a text badge when the bytes are refused. */
export function projectIcon(shelf, place, project, icon) {
  if (!icon?.object_id) return null;
  const src = attempt(() => mediaPaths.icon({selector: project.selector, object: icon.object_id, version: icon.version,
    sha256: icon.sha256}));
  if (!src) return null;
  const key = `icon:${place}:${project.id}:${icon.version}:${icon.sha256}`;
  return shelf.image(key, src, {className: "project-icon", alt: "", width: 20, height: 20}, () => initial(project.name));
}

function thumbnail(item, shelf) {
  if (!item.download) return el("p", {className: "hint", text: "The exact bytes for this item are not available."});
  if (item.thumb) {
    return shelf.image(`thumb:${item.key}:${item.sha256}`, item.thumb, {className: "media-thumb", alt: `Preview of ${item.label}`},
      () => unavailable(item));
  }
  if (item.kind) return el("span", {className: "badge media-kind", text: `${kindLabels[item.kind]} · open in the inspector`});
  return el("p", {className: "hint", text: "Download only. This format does not open in the browser."});
}

/** Thumbnail, Inspect/Compare and Download for one item; `viewable` is the inline subset it opens with. */
export function mediaCard(item, viewable, media) {
  const index = viewable.indexOf(item);
  const open = mode => event => media.open(viewable, index, event.currentTarget, mode);
  return el("div", {className: "media-card"},
    thumbnail(item, media.shelf),
    el("div", {className: "media-actions"},
      index >= 0 ? button("Inspect", open("single"), {data: {key: `inspect:${item.key}`}, attrs: {"aria-label": `Inspect ${item.label}`}}) : null,
      index >= 0 && viewable.length > 1
        ? button("Compare", open("compare"), {data: {key: `compare:${item.key}`}, attrs: {"aria-label": `Compare ${item.label}`}})
        : null,
      downloadLink(item)));
}

/** Cards aligned with `items`, sharing one inspectable list for Next/Previous and comparison. */
export function mediaCards(items, media) {
  const viewable = items.filter(item => item.kind);
  return items.map(item => mediaCard(item, viewable, media));
}

/** Inspector state: closed, a single item, or two items side by side. Pure, so it is testable without a DOM. */
export class InspectorModel {
  items = [];
  mode = "closed";
  left = 0;
  right = 0;

  get comparable() { return this.items.length > 1; }
  get current() { return this.items[this.left] ?? null; }

  open(items, index, mode = "single") {
    if (!Array.isArray(items) || !items.length || !items.every(item => item?.kind && item.src)) {
      throw new Error("Only inline media can open in the inspector");
    }
    this.items = items;
    this.left = Number.isInteger(index) && index >= 0 && index < items.length ? index : 0;
    this.right = (this.left + 1) % items.length;
    this.mode = "single";
    if (mode === "compare") this.compare();
  }

  compare() {
    if (this.mode !== "closed" && this.comparable) this.mode = "compare";
  }

  single() {
    if (this.mode !== "closed") this.mode = "single";
  }

  step(delta) {
    if (this.mode === "closed") return;
    const count = this.items.length;
    this.left = (((this.left + delta) % count) + count) % count;
  }

  pick(side, index) {
    if (this.mode === "closed" || !["left", "right"].includes(side)) return;
    if (Number.isInteger(index) && index >= 0 && index < this.items.length) this[side] = index;
  }

  close() {
    this.items = [];
    this.mode = "closed";
    this.left = 0;
    this.right = 0;
  }
}

function fitToggle(stage) {
  const toggle = button("Actual size", () => {
    const actual = stage.classList.toggle("actual");
    toggle.setAttribute("aria-pressed", actual ? "true" : "false");
  }, {className: "fit-toggle", attrs: {"aria-pressed": "false"}});
  return toggle;
}

function mediaElement(item, onError) {
  const tag = {image: "img", video: "video", audio: "audio"}[item.kind];
  const attrs = item.kind === "image" ? {alt: item.label, src: item.src} : {controls: true, preload: "metadata", src: item.src};
  const node = el(tag, {className: "stage-media", attrs});
  node.addEventListener("error", () => {
    if (released(node) || !node.isConnected) return;
    onError();
    const focused = node.contains(document.activeElement);
    const message = unavailable(item);
    node.closest(".stage")?.querySelector(".fit-toggle")?.remove();
    blankMedia(node);
    node.replaceWith(message);
    if (focused) (message.querySelector("a") ?? document.getElementById("inspector-title"))?.focus();
  });
  return node;
}

function stage(item, slot, onError) {
  const frame = el("div", {className: "stage-frame"}, mediaElement(item, onError));
  const figure = el("figure", {className: "stage", data: {slot}});
  figure.append(item.kind === "image" ? fitToggle(figure) : el("span", {className: "badge media-kind", text: kindLabels[item.kind]}),
    frame, el("figcaption", {}, mediaFacts(item), downloadLink(item)));
  return figure;
}

function position(model) {
  return `${model.left + 1} of ${model.items.length}: ${model.current.label}`;
}

/** The accessible media dialog. Escape and Close return focus to the control that opened it. */
export class MediaInspector {
  model = new InspectorModel();
  #dialog = null;
  #trigger = null;
  #onError;

  /** `onError()` runs when inspected media fails to load, so the page can recheck its session. */
  constructor(onError = () => {}) {
    this.#onError = onError;
  }

  get open() { return this.#dialog !== null; }

  show(items, index, trigger, mode = "single") {
    this.teardown();
    this.model.open(items, index, mode);
    this.#trigger = {node: trigger ?? null, key: trigger?.dataset?.key ?? null};
    this.#dialog = el("dialog", {className: "inspector", attrs: {role: "dialog", "aria-modal": "true", "aria-labelledby": "inspector-title"},
      on: {cancel: event => {
        event.preventDefault();
        this.close();
      }}});
    document.body.append(this.#dialog);
    this.#dialog.showModal();
    this.#render("inspector:close");
  }

  #render(focusKey) {
    releaseMedia(this.#dialog);
    this.#dialog.replaceChildren(this.#header(), this.#body());
    this.#dialog.querySelector(`[data-key="${focusKey}"]`)?.focus();
  }

  #header() {
    const {model} = this;
    const modes = [["single", "Single view"], ["compare", "Side by side"]].map(([mode, label]) => button(label, () => {
      model[mode]();
      this.#render(`inspector:${mode}`);
    }, {data: {key: `inspector:${mode}`}, attrs: {"aria-pressed": model.mode === mode ? "true" : "false"}}));
    return el("div", {className: "inspector-head"},
      el("h2", {text: model.mode === "compare" ? "Compare media" : "Inspect media", attrs: {id: "inspector-title", tabindex: -1}}),
      model.comparable ? el("div", {className: "inspector-modes", attrs: {role: "group", "aria-label": "Layout"}}, ...modes) : null,
      button("Close", () => this.close(), {data: {key: "inspector:close"}}));
  }

  #body() {
    const {model} = this;
    if (model.mode === "compare") return el("div", {className: "inspector-compare"}, this.#column("left"), this.#column("right"));
    const stepper = model.comparable ? el("div", {className: "inspector-stepper"},
      button("Previous", () => this.#step(-1), {data: {key: "inspector:previous"}}),
      el("span", {className: "position", text: position(model), attrs: {"aria-live": "polite"}}),
      button("Next", () => this.#step(1), {data: {key: "inspector:next"}})) : null;
    return el("div", {className: "inspector-single"}, stepper, stage(model.current, "single", this.#onError));
  }

  #column(side) {
    const {model} = this;
    const id = `inspector-${side}`;
    const label = side === "left" ? "Left item" : "Right item";
    const select = el("select", {attrs: {id}, data: {key: `inspector:${side}`}, on: {change: event => {
      model.pick(side, Number(event.currentTarget.value));
      this.#replace(side, model.items[model[side]]);
    }}}, ...model.items.map((item, index) => el("option", {text: `${index + 1}. ${item.label}`,
      attrs: {value: index, selected: index === model[side]}})));
    return el("section", {className: "compare-column", attrs: {"aria-label": label}},
      el("label", {className: "field", text: label, attrs: {for: id}}), select, stage(model.items[model[side]], side, this.#onError));
  }

  #step(delta) {
    this.model.step(delta);
    this.#replace("single", this.model.current);
    this.#dialog.querySelector(".position").textContent = position(this.model);
  }

  #replace(slot, item) {
    const old = this.#dialog.querySelector(`[data-slot="${slot}"]`);
    releaseMedia(old);
    old.replaceWith(stage(item, slot, this.#onError));
  }

  close() {
    const {node, key} = this.#trigger ?? {};
    this.teardown();
    const target = node?.isConnected ? node : key && document.querySelector(`[data-key="${CSS.escape(key)}"]`);
    target?.focus();
  }

  /** Remove the dialog and blank its media without moving focus, for auth refusal and pagehide. */
  teardown() {
    const dialog = this.#dialog;
    this.#dialog = null;
    this.#trigger = null;
    this.model.close();
    if (!dialog) return;
    releaseMedia(dialog);
    if (dialog.open) dialog.close();
    dialog.remove();
  }
}
