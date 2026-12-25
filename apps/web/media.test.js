import assert from "node:assert/strict";
import {test} from "node:test";
import {releaseMedia} from "./dom.js";
import {InspectorModel} from "./inspector-model.js";
import {MediaInspector, attachmentItem, inlineKind, originalItem, typeFromName} from "./media-view.js";
import {applySavedNav, canonicalSelector, describe, extractNav, mediaPaths, navToHash, parseNavHash, paths, projectSelector} from "./routes.js";

const selector = projectSelector("project.one");
const sha = "a".repeat(64);
const other = "0123456789abcdef".repeat(4);
const attachmentTarget = {selector, ticket: "T-1", attachment: "att 1", representation: "original", version: "7", sha256: sha};
const originalTarget = {selector, round: "r1", item: "i1", target: "t1", reference: "ref1", version: "3", sha256: sha};

test("builds the exact attachment, media original and project icon paths", () => {
  assert.equal(selector, "p1_70726f6a6563742e6f6e65");
  assert.equal(mediaPaths.attachment(attachmentTarget),
    `/v1/web/projects/${selector}/tickets/T-1/attachments/att%201/original?object_version=7&sha256=${sha}`);
  assert.equal(mediaPaths.attachment({...attachmentTarget, representation: "preview"}, true),
    `/v1/web/projects/${selector}/tickets/T-1/attachments/att%201/preview?object_version=7&sha256=${sha}&download=1`);
  assert.equal(mediaPaths.original(originalTarget),
    `/v1/web/projects/${selector}/media/r1/i1/t1/ref1?object_version=3&sha256=${sha}`);
  assert.equal(mediaPaths.original(originalTarget, true),
    `/v1/web/projects/${selector}/media/r1/i1/t1/ref1?object_version=3&sha256=${sha}&download=1`);
  assert.equal(mediaPaths.icon({selector, object: "obj-9", version: "12", sha256: other}),
    `/v1/web/projects/${selector}/icon/obj-9?object_version=12&sha256=${other}`);
  assert.equal(mediaPaths.attachment({...attachmentTarget, ticket: "é"}).split("/")[6], "%C3%A9");
});

test("accepts only canonical project selectors", () => {
  assert.ok(canonicalSelector(selector));
  assert.ok(canonicalSelector(projectSelector("é")));
  for (const bad of ["", "p1_", "p1_4", "p1_4A", "P1_41", "p1_41x", "p2_41", "p1_00", "p1_0a", "p1_7f", "p1_ff", "p1_c328",
    `p1_${"41".repeat(513)}`, null, 41]) {
    assert.equal(canonicalSelector(bad), false, String(bad));
    assert.throws(() => mediaPaths.icon({selector: bad, object: "o", version: "1", sha256: sha}), /selector/);
  }
});

test("rejects non-decimal versions, non-canonical digests, unsafe IDs and unknown representations", () => {
  for (const version of ["0", "01", "1.0", "-1", "+1", "1e3", " 1", "", "9223372036854775808", 7, null]) {
    assert.throws(() => mediaPaths.attachment({...attachmentTarget, version}), /version/, String(version));
  }
  for (const sha256 of [sha.toUpperCase(), "a".repeat(63), "a".repeat(65), `${"a".repeat(63)}g`, "", null]) {
    assert.throws(() => mediaPaths.original({...originalTarget, sha256}), /SHA-256/, String(sha256));
  }
  for (const id of ["", ".", "..", "a/b", "a?b", "a#b", "%41", "a\nb", "a\u0085b", "x".repeat(513), undefined, 5]) {
    assert.throws(() => mediaPaths.original({...originalTarget, reference: id}), /identifier/, JSON.stringify(id));
    assert.throws(() => mediaPaths.attachment({...attachmentTarget, attachment: id}), /identifier/, JSON.stringify(id));
  }
  assert.equal(mediaPaths.icon({selector, object: "x".repeat(512), version: "1", sha256: sha}).length > 512, true);
  assert.throws(() => mediaPaths.attachment({...attachmentTarget, representation: "thumbnail"}), /representation/);
});

test("allows only the safe inline media types", () => {
  const inline = {"image/png": "image", "image/jpeg": "image", "image/webp": "image", "video/mp4": "video", "video/webm": "video",
    "audio/mpeg": "audio", "audio/ogg": "audio", "audio/wav": "audio", "audio/x-wav": "audio"};
  for (const [mime, kind] of Object.entries(inline)) assert.equal(inlineKind(mime), kind, mime);
  for (const mime of ["image/svg+xml", "text/html", "application/xhtml+xml", "application/xml", "text/xml", "application/pdf",
    "image/gif", "text/plain", "application/octet-stream", "application/zip", "IMAGE/PNG", "image/png; charset=x", "", null, undefined]) {
    assert.equal(inlineKind(mime), null, String(mime));
  }
  assert.equal(typeFromName("shot.PNG"), "image/png");
  assert.equal(typeFromName("clip.webm"), "video/webm");
  assert.equal(typeFromName("voice.wav"), "audio/wav");
  for (const name of ["vector.svg", "page.html", "doc.pdf", "notes.txt", "noext", "x.constructor", "x.__proto__", null]) {
    assert.equal(inlineKind(typeFromName(name)), null, String(name));
  }
});

function attachmentRow(fields) {
  return {id: "a1", project_id: "project.one", task_id: "T-1", version: "4", sha256: sha, media_type: "image/png",
    display_name: "shot.png", preview_available: false, availability: "available", ...fields};
}

test("attachment items show safe thumbnails and download everything else", () => {
  const png = attachmentItem(attachmentRow({preview_available: true, preview: {version: "2", sha256: other}}), selector);
  assert.equal(png.kind, "image");
  assert.match(png.src, /\/attachments\/a1\/original\?object_version=4&sha256=a{64}$/);
  assert.match(png.thumb, new RegExp(`/attachments/a1/preview\\?object_version=2&sha256=${other}$`));
  assert.equal(png.download, `${png.src}&download=1`);
  const plain = attachmentItem(attachmentRow({}), selector);
  assert.equal(plain.thumb, plain.src, "safe original image without a preview");
  const badPreview = attachmentItem(attachmentRow({preview_available: true, preview: {version: "2", sha256: "BAD"}}), selector);
  assert.equal(badPreview.thumb, badPreview.src);
  for (const mime of ["application/pdf", "image/gif", "text/plain", "application/octet-stream", "image/svg+xml"]) {
    const item = attachmentItem(attachmentRow({media_type: mime, preview_available: true, preview: {version: "2", sha256: other}}), selector);
    assert.deepEqual([item.kind, item.src, item.thumb], [null, null, null], mime);
    assert.match(item.download, /original\?object_version=4&sha256=a{64}&download=1$/);
  }
  const video = attachmentItem(attachmentRow({media_type: "video/mp4"}), selector);
  assert.deepEqual([video.kind, video.thumb], ["video", null]);
  const missing = attachmentItem(attachmentRow({sha256: null}), selector);
  assert.deepEqual([missing.kind, missing.src, missing.download], [null, null, null]);
  assert.equal(attachmentItem(attachmentRow({}), "p1_4A").download, null);
});

test("Media review originals use the round, item, target and reference path", () => {
  const summary = {id: "item-1", project_id: "project.one", round_id: "round-1", target_id: "target-1"};
  const clip = originalItem(summary, {reference_id: "ref-1", version: "5", sha256: sha, filename: "clip.mp4", size: "1024"}, selector);
  assert.equal(clip.kind, "video");
  assert.equal(clip.src, `/v1/web/projects/${selector}/media/round-1/item-1/target-1/ref-1?object_version=5&sha256=${sha}`);
  assert.equal(clip.download, `${clip.src}&download=1`);
  assert.equal(clip.size, "1024");
  const svg = originalItem(summary, {reference_id: "ref-2", version: "5", sha256: sha, filename: "logo.svg", size: "9"}, selector);
  assert.deepEqual([svg.kind, svg.src, svg.mime], [null, null, null]);
  assert.match(svg.download, /download=1$/);
  const forged = originalItem({...summary, round_id: "../x"}, {reference_id: "r", version: "5", sha256: sha, filename: "a.png", size: "1"}, selector);
  assert.deepEqual([forged.kind, forged.src, forged.download], [null, null, null], "a slash cannot reach the path");
});

const viewable = [1, 2, 3].map(index => ({key: `k${index}`, label: `item ${index}`, kind: "image", src: `/v1/web/x${index}`}));

test("inspector state moves between single view and side-by-side comparison", () => {
  const model = new InspectorModel();
  assert.equal(model.mode, "closed");
  model.compare();
  assert.equal(model.mode, "closed", "compare needs an open inspector");
  model.open(viewable, 2);
  assert.deepEqual([model.mode, model.left, model.right, model.current.key], ["single", 2, 0, "k3"]);
  model.step(1);
  assert.equal(model.current.key, "k1");
  model.step(-2);
  assert.equal(model.current.key, "k2");
  model.compare();
  assert.equal(model.mode, "compare");
  model.pick("right", 2);
  model.pick("right", 9);
  model.pick("left", -1);
  model.pick("middle", 0);
  assert.deepEqual([model.left, model.right], [1, 2]);
  model.single();
  assert.equal(model.mode, "single");
  model.open(viewable, 99, "compare");
  assert.deepEqual([model.mode, model.left, model.right], ["compare", 0, 1]);
  model.open(viewable.slice(0, 1), 0, "compare");
  assert.equal(model.mode, "single", "one item cannot be compared");
  assert.equal(model.comparable, false);
  assert.throws(() => model.open([], 0), /inline media/);
  assert.throws(() => model.open([{kind: null, src: null}], 0), /inline media/);
});

test("teardown on auth refusal closes the inspector and blanks every media element", () => {
  const inspector = new MediaInspector();
  inspector.model.open(viewable, 1, "compare");
  inspector.teardown();
  assert.deepEqual([inspector.model.mode, inspector.model.items.length, inspector.open], ["closed", 0, false]);
  const calls = [];
  const media = name => ({
    dataset: {},
    pause: () => calls.push(`${name}:pause`),
    load: () => calls.push(`${name}:load`),
    removeAttribute: attr => calls.push(`${name}:remove-${attr}`),
  });
  const image = {dataset: {}, removeAttribute: attr => calls.push(`img:remove-${attr}`)};
  const nodes = [media("video"), media("audio"), image];
  releaseMedia({querySelectorAll: query => (query === "img, video, audio" ? nodes : [])});
  assert.deepEqual(calls, ["video:pause", "video:remove-src", "video:load", "audio:pause", "audio:remove-src", "audio:load", "img:remove-src"]);
  assert.ok(nodes.every(node => node.dataset.released === "true"));
  releaseMedia(null);
});

test("Media review asks for media only and shares the Needs You capability and live class", () => {
  assert.equal(paths.mediaReviews("project.one", null), `/v1/workspace?surface=requests&project_id=${selector}&owner_inbox_kind=media&limit=50`);
  assert.doesNotMatch(paths.inbox({}, null), /owner_inbox_kind/);
  assert.deepEqual(describe(paths.mediaReviews("project.one", null)), {project: selector, classes: ["needs_you"], capability: "needs_you_read"});
});

test("Media review survives a reload", () => {
  const state = {};
  const saved = navToHash(extractNav({surface: "project", project: "p", tab: "media", filters: {}}));
  assert.equal(applySavedNav(state, parseNavHash(saved), [{id: "p"}]), true);
  assert.deepEqual([state.surface, state.project, state.tab], ["project", "p", "media"]);
  // The former place beside All Tickets is gone. A saved link to it opens the start page.
  assert.equal(applySavedNav(state, parseNavHash("#surface=media"), [{id: "p"}]), true);
  assert.deepEqual([state.surface, state.tab], ["all", "tickets"]);
});
