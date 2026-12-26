/* What stands side by side in a card. The shared Rust rule decides it (checklist-web-core, media_rules), so no page has its own. */
import {el} from "./dom.js";
import {adviceMark} from "./glyphs.js";
import {desktop, isDesktop} from "./media-host.js";
import {downloadLink, originalItem, typeFromName} from "./media-view.js";
import {factsOf} from "./direction-groups.js";

const isSound = name => typeFromName(name)?.startsWith("audio/") === true;
const isVideo = name => /\.(mp4|webm|mov|m4v|avi|mkv|mpe?g)$/i.test(name);
const isPicture = name => /\.(png|jpe?g|webp|gif|heic|heif|tiff?|bmp|avif)$/i.test(name);
const isVisual = name => isVideo(name) || isPicture(name);

const missingWords = {missing: "An agent must add it.", unavailable: "Its file cannot be read now."};

/** The files that only a desktop app can show are no refusal there: it decodes a MOV, and its own web engine moves a GIF. */
function forRules(file) {
  return {...file, filename: file.filename.normalize("NFC"), host_supported: desktop().can("frames") && /\.(mov|m4v|gif)$/i.test(file.filename)};
}

/** The pieces, the plain name and the rate of an item by the shared rule. A list of sounds or texts has no pictures to arrange. */
export function arrangement(core, row, layout) {
  const isOpen = ["audio_compare", "text_compare", "generic"].includes(layout.kind), files = row.originals.filter(file => !isOpen || isVisual(file.filename));
  const shown = JSON.parse(core.mediaDisplay(JSON.stringify({originals: files.map(forRules), review: row.review, title: row.title, metadata: factsOf(row), layout})));
  const file = index => (index === null ? null : files[index]);
  return {
    label: shown.label ?? row.title, candidates: row.review.candidates, rate: shown.frame_rate, isStill: shown.is_still,
    main: shown.main.map(piece => ({...piece, file: file(piece.index)})), others: shown.others.map(piece => ({...piece, file: file(piece.index)})),
    rest: [...shown.rest.map(file), ...row.originals.filter(one => !files.includes(one))],
  };
}

/** A take whose file is missing keeps its place, so that nobody takes the earlier one for the new one. Only the name of a missing take replaces the place
 * that the rule keeps free for one: another missing file, such as a model sheet, says nothing about the take. */
function withMissing({main}, row) {
  const gone = row.missing.filter(file => file.take !== false && file.label), pieces = main.filter(piece => piece.file || !gone.length);
  const places = gone.map(file => ({label: file.candidate && row.review.candidates > 1 ? `Candidate ${file.candidate}` : file.label, file: null, candidate: file.candidate,
    reason: `“${file.label}” is not here. ${missingWords[file.reason]}`}));
  const takes = pieces.filter(piece => !piece.file?.reference), references = pieces.filter(piece => piece.file?.reference);
  return [...takes, ...places, ...references].map(piece => (piece.file || piece.candidate !== undefined ? piece : {...piece, reason: `${piece.reason} An agent must add it.`}));
}

/** The place of a file for the desktop app. It resolves the IDs itself and gives back no path. */
const targetOf = (row, file) => ({project_id: row.project_id, round_id: row.round_id, item_id: row.id ?? row.item_id, target_id: row.target_id,
  reference_id: file.reference_id, version: file.version, sha256: file.sha256});

function pieceOf(row, {file, label, reason, kind}, selector) {
  const item = file && originalItem({...row, id: row.item_id ?? row.id}, file, selector), isShown = Boolean(item?.src) || (Boolean(file) && desktop().can("frames"));
  return {label, name: file?.filename ?? "", src: reason || !isShown ? null : item.src ?? item.path, reason, video: kind === "video", size: file?.size, sha256: file?.sha256,
    target: file && targetOf(row, file), candidate: file?.candidate ?? null, className: file?.reference ? "reference" : null, help: () => item && downloadLink(item)};
}

/** The captions say which candidate an agent suggests, also with several suggestions. On the desktop each one has the key of the app's strip. */
function captionOf(row, piece, {rate, isFirst}) {
  const several = row.review.candidates > 1, place = piece.candidate;
  return [
    several && place && isDesktop() ? el("kbd", {text: place, attrs: {"aria-hidden": "true"}}) : null,
    several && row.advised_candidates.includes(place) ? adviceMark("Suggested") : null,
    isFirst && piece.video && rate ? el("span", {className: "micro quiet rate", text: `${Number(rate.toFixed(2))} fps`, attrs: {title: "The rate that the item states"}}) : null,
  ];
}

/** Draws the loaded picture once, very small, and looks for see-through pixels. Only then a backdrop stands behind it. */
function backdropFor(piece) {
  const pen = Object.assign(document.createElement("canvas"), {width: 32, height: 32}).getContext("2d", {willReadFrequently: true}), {node, screen} = piece;
  pen.drawImage(node, 0, 0, 32, 32);
  const {data} = pen.getImageData(0, 0, 32, 32);
  screen.classList.toggle("cutout", data.some((value, at) => at % 4 === 3 && value < 250));
  // A small picture that is drawn larger than it is keeps sharp pixels. A painting that is drawn smaller stays smooth.
  screen.classList.toggle("pixels", node.naturalWidth < screen.clientWidth * (window.devicePixelRatio || 1));
}

/** The pictures of a card in their places. `ctx` is what all cards of the page share. */
export function pictureSlot(row, shown, ctx) {
  const {layout, selector, deck} = ctx, pieces = withMissing(shown, row).map(piece => ({...pieceOf(row, piece, selector), candidate: piece.file?.reference ? null : piece.file?.candidate ?? piece.candidate ?? null}));
  if (!pieces.length) return null;
  const key = ["card", row.id, row.target_id, shown.rate, ...pieces.flatMap(piece => [piece.label, piece.src ?? piece.reason])].join("|");
  const first = pieces.findIndex(piece => piece.video && piece.src);
  return deck.slot(key, pieces, {
    name: shown.label, rate: layout.loops ? shown.rate : null, isSharp: layout.loops, onRequest: !layout.loops, hasLine: layout.loops, drawn: backdropFor,
    dress: place => captionOf(row, pieces[place], {rate: layout.loops ? shown.rate : null, isFirst: place === first}), open: place => ctx.look(row, shown, pieces[place]),
  });
}

/** One small piece by itself: a direction, a picture in the list, another reference or an example. */
export function smallSlot(row, piece, ctx, {key, name, group = null, rate = null}) {
  const small = pieceOf(row, piece, ctx.selector);
  return ctx.deck.slot([key, row.id, small.src ?? small.reason, rate].join("|"), [small], {name, rate, isSharp: true, group, drawn: backdropFor});
}

export const soundsOf = row => row.originals.filter(file => isSound(file.filename));
export const documentsOf = row => row.originals.filter(file => !isSound(file.filename) && !isVisual(file.filename));
