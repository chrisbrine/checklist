/* Milestone 3 media: verified same-origin thumbnails, downloads, project icons and the media inspector. */
import {blankMedia, button, el, facts, released, releaseMedia} from "./dom.js";
import {InspectorModel} from "./inspector-model.js";
import {mediaPaths} from "./routes.js";
import {isImageFile, isVideoFile} from "./web-helpers.js";

const inlineTypes = {
  image: ["image/png", "image/jpeg", "image/webp"],
  video: ["video/mp4", "video/webm"],
  audio: ["audio/mpeg", "audio/ogg", "audio/wav", "audio/x-wav"],
};
const extensionTypes = {
  png: "image/png", jpg: "image/jpeg", jpeg: "image/jpeg", webp: "image/webp", mp4: "video/mp4", webm: "video/webm",
  mp3: "audio/mpeg", ogg: "audio/ogg", oga: "audio/ogg", wav: "audio/wav",
};
const textExtensions = {md: "markdown", markdown: "markdown", xml: "test", trx: "test", txt: "text", log: "text", json: "text", csv: "text"};
const kindLabels = {image: "Image", video: "Video", audio: "Audio"};

export const unavailableText = "Media preview unavailable or not granted for this project.";

/** The inline destination for an exact MIME type, or null when the bytes may only download. */
export const inlineKind = mime => Object.keys(inlineTypes).find(kind => inlineTypes[kind].includes(mime)) ?? null;

/** A MIME type inferred from a file name for media originals, whose rows carry no type. */
export function typeFromName(name) {
  const ext = /\.([A-Za-z0-9]{2,5})$/.exec(typeof name === "string" ? name : "")?.[1].toLowerCase();
  return Object.hasOwn(extensionTypes, ext ?? "") ? extensionTypes[ext] : null;
}

/** Whether a file name is a verified text, Markdown or test-result file readable in the text inspector (rows 99, 155). */
function textFileKind(name) {
  const ext = /\.([A-Za-z0-9]{2,8})$/.exec(typeof name === "string" ? name : "")?.[1].toLowerCase();
  return Object.hasOwn(textExtensions, ext ?? "") ? textExtensions[ext] : null;
}

const attempt = build => { try { return build(); } catch { return null; } };

/** One display item. `build(download)` makes the exact original path; `thumb()` an optional preview path. */
function mediaItem(meta, build, thumb) {
  const src = attempt(() => build(false)), kind = src ? inlineKind(meta.mime) : null;
  return {...meta, kind, src: kind ? src : null, path: src, thumb: kind === "image" ? (thumb && attempt(thumb)) || src : null, download: src ? attempt(() => build(true)) : null};
}

const isUnavailableRow = row => Boolean(row.cleaned_at || (row.availability && row.availability !== "available"));
const attachmentMeta = (row, blocked) => ({
  key: `attachment:${row.project_id}:${row.id}`, label: row.display_name, mime: row.media_type, size: row.size ?? null,
  version: row.version, sha256: row.sha256, description: row.description ?? null, availability: row.availability ?? "available",
  cleaned_at: row.cleaned_at ?? null, kept: row.kept ?? true, revision: row.revision ?? null, added_at: row.added_at ?? null,
  is_reference: row.is_reference ?? false, textKind: blocked ? null : textFileKind(row.display_name),
});

/** A ticket attachment; unavailable or cleaned rows carry no media path so they never offer Inspect or Download. */
export function attachmentItem(row, selector) {
  const blocked = isUnavailableRow(row), target = {selector, ticket: row.task_id, attachment: row.id};
  const preview = !blocked && row.preview_available && row.preview
    ? () => mediaPaths.attachment({...target, representation: "preview", version: row.preview.version, sha256: row.preview.sha256}) : null;
  return mediaItem(attachmentMeta(row, blocked),
    download => (blocked ? null : mediaPaths.attachment({...target, representation: "original", version: row.version, sha256: row.sha256}, download)),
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
  if (isVideoFile(file.label)) return "video";
  return isImageFile(file.label) ? "image" : null;
}

/** Why the page has no picture of a file. */
function reason(file) {
  if (["video", "image"].includes(file.kind)) return null;
  return file.kind === "audio" ? "A sound has no picture. Open the details to listen to it."
    : "This browser does not show files of this format. Download it, or look at it in the Mac app.";
}

/** Whether an item has only still pictures. */
export const isStill = row => Boolean(row.originals?.length) && row.originals.every(file => pictureKind({kind: inlineKind(typeFromName(file.filename)), label: file.filename}) === "image");

function plainName(file) {
  const name = (file.label ?? "").replace(/\.[^.]*$/, "").normalize("NFC");
  return pictureKind(file) === "image" && name.includes(" ") && /^[\p{L} ]{1,40}$/u.test(name) ? name : null;
}

function withNames(files, count) {
  const takes = files.filter(file => !file.reference).sort((a, b) => (a.candidate ?? 0) - (b.candidate ?? 0)), names = takes.map(plainName);
  const isClear = takes.length === count && takes.every((file, at) => file.candidate === at + 1 && names[at]) && new Set(names.map(name => name.toLowerCase())).size === count;
  return files.map(file => ({...file, name: !file.candidate || count < 2 ? "" : isClear ? names[file.candidate - 1] : `Candidate ${file.candidate}`}));
}

/** The pictures of a waiting take, matching Mac TakeArrangement and `apps/macos/Tests/Shared/take-pieces.json`. */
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
  if (!files.some(file => file.own && !file.reference)) files = files.map(file => (file.own ? {...file, reference: null} : file));
  const references = files.filter(file => file.reference && pictureKind(file)).sort((a, b) => a.reference.place - b.reference.place);
  const compared = references.find(file => pictureKind(file) === "video") ?? references[0], shown = files.filter(file => !file.reference && !file.reason);
  const hasPlace = file => !file.reason || (file.own ?? !shown.some(other => other.candidate === file.candidate));
  const takes = files.filter(file => !file.reference && hasPlace(file));
  const main = takes.map(file => ({file, label: file.name || (compared ? "New take" : "Take")}));
  if (compared) main.push({file: compared, label: compared.reference.label});
  return {main, others: references.filter(file => file !== compared), rest: files.filter(file => !takes.includes(file) && !references.includes(file))};
}

/** Plain metadata for one item; verification digest stands inside inspector details. */
function mediaFacts(item) {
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
  const src = attempt(() => mediaPaths.icon({selector: project.selector, object: icon.object_id, version: icon.version, sha256: icon.sha256}));
  if (!src) return null;
  const key = `icon:${place}:${project.id}:${icon.object_id}:${icon.version}:${icon.sha256}`;
  return shelf.image(key, src, {className: "project-icon", alt: "", width: 20, height: 20}, () => initial(project.name));
}

function thumbnail(item, shelf) {
  if (!item.download) return el("p", {className: "hint", text: "The exact bytes for this item are not available."});
  if (item.thumb) {
    return shelf.image(`thumb:${item.key}:${item.sha256}`, item.thumb, {className: "media-thumb", alt: `Preview of ${item.label}`}, () => unavailable(item));
  }
  if (item.kind) return el("span", {className: "badge media-kind", text: `${kindLabels[item.kind]} · open in the inspector`});
  return el("p", {className: "hint", text: item.textKind ? "Text file · open in the inspector or download." : "Download only. This format does not open in the browser."});
}

/** Thumbnail, Inspect/Compare and Download for one item; `viewable` is the inline subset it opens with. */
function mediaCard(item, viewable, media) {
  const index = viewable.indexOf(item);
  const open = mode => event => media.open(viewable, index, event.currentTarget, mode);
  return el("div", {className: "media-card"},
    thumbnail(item, media.shelf),
    el("div", {className: "media-actions"},
      index >= 0 ? button("Inspect", open("single"), {data: {key: `inspect:${item.key}`}, attrs: {"aria-label": `Inspect ${item.label}`}}) : null,
      index >= 0 && viewable.length > 1 ? button("Compare", open("compare"), {data: {key: `compare:${item.key}`}, attrs: {"aria-label": `Compare ${item.label}`}}) : null,
      downloadLink(item)));
}

/** Cards aligned with `items`, sharing one inspectable list for Next/Previous and comparison. */
export function mediaCards(items, media) {
  const viewable = items.filter(item => item.kind);
  return items.map(item => mediaCard(item, viewable, media));
}

function fitToggle(stage) {
  const toggle = button("Actual size", () => {
    toggle.setAttribute("aria-pressed", String(stage.classList.toggle("actual")));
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
    const focused = node.contains(document.activeElement), message = unavailable(item);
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

const position = model => `${model.left + 1} of ${model.items.length}: ${model.current.label}`;

/** Return keyboard focus to the trigger control that opened an inspector dialog. */
export const restoreInspectorFocus = trigger =>
  (trigger?.node?.isConnected ? trigger.node : trigger?.key && document.querySelector(`[data-key="${CSS.escape(trigger.key)}"]`))?.focus();

/** Close and remove an inspector `<dialog>`, releasing media if requested. */
export function dismissInspectorDialog(dialog, clearMedia = false) {
  if (!dialog) return;
  if (clearMedia) releaseMedia(dialog);
  if (dialog.open) dialog.close();
  dialog.remove();
}

/** The accessible media dialog. Escape and Close return focus to the control that opened it. */
export class MediaInspector {
  model = new InspectorModel();
  #dialog = null;
  #trigger = null;
  #onError;
  #review;

  constructor(onError = () => {}) { this.#onError = onError; }
  get open() { return this.#dialog !== null; }

  show(items, index, trigger, mode = "single", review = null) {
    this.teardown();
    this.#review = review;
    this.model.open(items, index, mode);
    this.#trigger = {node: trigger ?? null, key: trigger?.dataset?.key ?? null};
    this.#dialog = el("dialog", {className: "inspector", attrs: {role: "dialog", "aria-modal": "true", "aria-labelledby": "inspector-title"},
      on: {cancel: event => { event.preventDefault(); event.stopPropagation?.(); this.close(); },
        keydown: event => { if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); event.stopImmediatePropagation?.(); this.close(); } }}});
    document.body.append(this.#dialog);
    this.#dialog.showModal();
    this.#render("inspector:close");
  }

  #render(focusKey) {
    releaseMedia(this.#dialog);
    this.#dialog.replaceChildren(this.#header(), this.#body());
    this.refreshReview();
    this.#dialog.querySelector(`[data-key="${focusKey}"]`)?.focus();
  }

  refreshReview() {
    if (!this.#review) return;
    const header = this.#dialog.querySelector(".inspector-head");
    const previous = header.querySelector(".review-actions");
    const active = previous?.contains(document.activeElement) && document.activeElement.dataset.key;
    previous?.remove();
    const review = this.#review();
    if (review) header.append(review);
    if (active) review?.querySelector(`[data-key="${CSS.escape(active)}"]`)?.focus({preventScroll: true});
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
    const {model} = this, id = `inspector-${side}`, label = side === "left" ? "Left item" : "Right item";
    const select = el("select", {attrs: {id}, data: {key: `inspector:${side}`}, on: {change: event => {
      model.pick(side, Number(event.currentTarget.value));
      this.#replace(side, model.items[model[side]]);
    }}}, ...model.items.map((item, index) => el("option", {text: `${index + 1}. ${item.label}`, attrs: {value: index, selected: index === model[side]}})));
    return el("section", {className: "compare-column", attrs: {"aria-label": label}},
      el("label", {className: "field", text: label, attrs: {for: id}}), select, stage(model.items[model[side]], side, this.#onError));
  }

  #step(delta) {
    this.model.step(delta);
    this.#replace("single", this.model.current);
    this.#dialog.querySelector(".position").textContent = position(this.model);
  }

  #replace(slot, item) { const old = this.#dialog.querySelector(`[data-slot="${slot}"]`); releaseMedia(old); old.replaceWith(stage(item, slot, this.#onError)); }
  close() { const trigger = this.#trigger; this.teardown(); restoreInspectorFocus(trigger); }
  teardown() { const dialog = this.#dialog; this.#dialog = this.#trigger = this.#review = null; this.model.close(); dismissInspectorDialog(dialog, true); }
}

const matchAttachment = (pane, ref) => (pane.sections.get("attachments")?.rows ?? [])
  .find(r => r.id === ref.attachmentId && r.sha256?.toLowerCase() === ref.sha256.toLowerCase()) ?? null;

async function resolveAttachmentRow(pane, view, ref) {
  let att = pane.sections.get("attachments");
  if (!att || att.status === "error") await pane.loadSection("attachments", false);
  let row = pane.view === view ? matchAttachment(pane, ref) : null;
  for (let hops = 0; !row && pane.view === view && hops < 20; hops += 1) {
    att = pane.sections.get("attachments");
    const cursor = att?.next;
    if (!cursor || att?.status === "error") break;
    await pane.loadSection("attachments", true);
    row = pane.view === view ? matchAttachment(pane, ref) : null;
    if (pane.sections.get("attachments")?.next === cursor) break;
  }
  return pane.view === view ? row : null;
}

/** Verify and open an embedded rich-content attachment reference across authorized attachment pages. */
export async function openEmbeddedMedia(pane, ref, trigger, notify) {
  const view = pane.view;
  if (view?.kind !== "ticket" || !ref?.attachmentId || !ref?.sha256) return false;
  const row = await resolveAttachmentRow(pane, view, ref);
  if (pane.view !== view) return false;
  const media = pane.app.media(view.project), item = row ? attachmentItem(row, media.selector) : null;
  if (!item?.path) { notify?.("Embedded attachment is unavailable."); return false; }
  if (item.kind) { media.open([item], 0, trigger, "single"); return true; }
  if (item.textKind) { pane.textInspector.show(item, trigger); return true; }
  notify?.("This attachment cannot be inspected inline."); return false;
}
