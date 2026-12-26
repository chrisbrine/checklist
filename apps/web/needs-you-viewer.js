/* The viewer of the page for one file, or for two versions side by side at the same size. It gives no credit for a look: only a desktop app can know that. */
import {blankMedia, button, el, note, releaseMedia, released} from "./dom.js";
import {downloadLink} from "./media-view.js";

const tags = {image: "img", video: "video", audio: "audio"};

function shown(item) {
  if (!item.kind) return note("This file could not be shown.");
  const node = el(tags[item.kind], {className: "stage-media", attrs: {src: item.src, ...(item.kind === "image" ? {alt: item.label} : {controls: true, preload: "metadata"})}});
  node.addEventListener("error", () => {
    if (released(node)) return;
    blankMedia(node);
    node.replaceWith(note("This file could not be shown."));
  });
  return node;
}

export class FileViewer {
  #dialog = null;

  /** `files` is one {label, item}, or two. `trigger` gets the focus back. */
  show(files, trigger) {
    this.clear();
    const [{item}] = files, title = files.length > 1 ? `Compare ${item.label}` : item.label;
    const dialog = el("dialog", {className: "inspector ask-viewer", attrs: {"aria-labelledby": "ask-viewer-title"}, on: {close: () => this.#ended(dialog, trigger)}},
      el("div", {className: "inspector-head"}, el("h2", {text: title, attrs: {id: "ask-viewer-title"}}), files.length > 1 ? null : downloadLink(item), button("Close", () => dialog.close(), {data: {key: "viewer:close"}})),
      el("div", {className: "ask-stage", data: {count: files.length}}, ...files.map(file => el("figure", {}, el("div", {className: "stage-frame"}, shown(file.item)), file.label ? el("figcaption", {text: file.label}) : null))));
    this.#dialog = dialog;
    document.body.append(dialog);
    dialog.showModal();
  }

  #ended(dialog, trigger) {
    if (this.#dialog !== dialog) return;
    this.clear();
    if (trigger?.isConnected) trigger.focus();
  }

  get isOpen() { return this.#dialog !== null; }

  /** Nothing of a file stays in the document. */
  clear() {
    releaseMedia(this.#dialog);
    this.#dialog?.remove();
    this.#dialog = null;
  }
}
