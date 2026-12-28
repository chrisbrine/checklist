import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {host, useHost} from "./host.js";
import {projectSelector} from "./routes.js";
import {installDom} from "./testing/fake-dom.js";

/* CL-825: which pictures a Media review card shows and what stands beside them. takes-browser.test.js looks at the drawn frames,
 * and takes-loading.test.js at how the files load. */
installDom();
const {clipStep} = await import("./take-stage.js");
const {mediaSummary} = await import("./inbox-media.js");
const {mediaPage} = await import("./project-view.js");
const {takePieces} = await import("./media-view.js");

const shared = JSON.parse(readFileSync(new URL("../macos/Tests/Shared/take-pieces.json", import.meta.url), "utf8"));
const selector = projectSelector("p");

/** One row as the server sends it: each file once, at its first place, with the place and the label of its last slot when that is a reference,
 * and whether one of its slots is that of the take itself (`own`). */
function row(files, fields = {review: {frame_rate: 8, suggestion: null}}, own = shared.own) {
  const names = [...new Set(files.map(file => file.name))], originals = names.map((name, at) => {
    const uses = files.filter(file => file.name === name), place = shared.slots.findIndex(slot => slot.id === uses.at(-1).slot);
    return {reference_id: `file-${at}`, version: "1", sha256: "a".repeat(64), size: "9", filename: name, candidate: uses[0].candidate ?? null,
      reference: place < 0 ? null : {place: place + 1, label: shared.slots[place].label}, take: own ? uses.some(use => use.slot === own) : null};
  });
  return {id: "i", project_id: "p", round_id: "r", target_id: "t", title: "Take 1", created_at: "2026-12-22T12:00:00Z", originals, ...fields};
}

test("a server that names no references gets no label of its own from the page", () => {
  const old = row([{slot: "reference", name: "earlier.mp4"}, {slot: "model_sheet", name: "sheet.png"}, {slot: "take", name: "take.mp4"}], {});
  for (const file of old.originals) { delete file.candidate; delete file.reference; }
  const {main, others} = takePieces(old, selector);
  assert.deepEqual(main.map(piece => piece.label), ["earlier.mp4", "take.mp4"]);
  assert.deepEqual(others.map(file => file.label), ["sheet.png"]);
  assert.deepEqual(takePieces({...old, originals: undefined}, selector), {main: [], others: [], rest: []});
});

/** The page with one row. The deck keeps what it is asked to draw. */
function card(item) {
  const drawn = [], app = {
    listContext: () => ({selected: null, projectName: () => "Project one", onSelect() {}}), media: () => ({selector}),
    deck: {paused: false, slot: (key, pieces, about) => { drawn.push({key, pieces, ...about}); return document.createElement("div"); }},
  };
  const [notice, list] = mediaPage({rows: [item], open_count: "1", has_more: false, next_cursor: null}, app).nodes;
  return {drawn, notice, list};
}

for (const {name, files, own = shared.own, ...wanted} of shared.cases) {
  test(`the pictures of a card, as in the Mac app: ${name}`, () => {
    const item = row(files, undefined, own), {others, rest} = takePieces(item, selector), [shown] = card(item).drawn;
    const main = (shown?.pieces ?? []).map(({label, name: file, reason}) => (file ? [label, file, ...(reason ? ["no picture"] : [])] : [label, null, "no file"]));
    assert.deepEqual({main, others: others.map(file => [file.reference.label, file.label]), rest: rest.map(file => file.label)}, wanted);
  });
}

test("candidates have the names of the Mac app: plain file names that tell them apart, else numbers", () => {
  const review = {frame_rate: null, suggestion: null}, names = (count, ...files) => takePieces(row(files.map(([candidate, name]) => ({slot: "take", name, candidate})),
    {review: {...review, candidates: count}}), selector).main.map(({label, file}) => [label, file.label]);
  const oils = "Old master oils.png", theater = "Painted theater.png", numbers = (...files) => files.map((file, at) => [`Candidate ${at + 1}`, file]);
  assert.deepEqual(names(2, [2, oils], [1, theater]), [["Old master oils", oils], ["Painted theater", theater]], "by name, in the same order on every card");
  assert.deepEqual(names(2, [1, "Rote Bälle.jpg"], [2, theater]), [["Painted theater", theater], ["Rote Bälle", "Rote Bälle.jpg"]]);
  for (const other of ["painted.png", "Look 2.png", "a_b c.png", `${"Long ".repeat(9)}name.png`]) assert.deepEqual(names(2, [1, oils], [2, other]), numbers(oils, other));
  assert.deepEqual(names(2, [1, "Same look.png"], [2, "same Look.jpg"]), numbers("Same look.png", "same Look.jpg"));
  assert.deepEqual(names(3, [1, oils], [2, theater]), numbers(oils, theater), "a third candidate has no picture");
  assert.deepEqual(names(2, [1, "One clip.mp4"], [2, "Two clip.mp4"]), numbers("One clip.mp4", "Two clip.mp4"), "only pictures go by their names");
});

test("the words of a suggestion stay text, and the card calls them advice", () => {
  const words = "<img src=x onerror=alert(1)> **Hands** <b>stop</b> too high.";
  const {list, notice} = card(row([{slot: "take", name: "take.mp4"}], {review: {frame_rate: 8, suggestion: {disposition: "needs_look", note: words, source: "agent"}}}));
  const said = list.querySelectorAll("p").find(node => node.classes.has("take-note"));
  assert.equal(said.textContent, words);
  assert.equal(said.childNodes.length, 0);
  assert.equal(list.querySelectorAll("img, b, a, script").length, 0);
  assert.match(list.textContent, /Suggested: Needs look By the agent that prepared this round\. This is advice, not a decision\./);
  assert.match(notice.textContent, /To decide, open Media review in the Checklist Mac app\./);
  assert.equal(list.querySelectorAll("button").length, 1, "only the title is a button beside the pictures");
});

test("an older server gives desktop users the same read-only explanation on the list and detail", t => {
  const before = host();
  t.after(() => useHost(before));
  useHost({kind: "desktop"});
  const item = row([{slot: "take", name: "take.mp4"}]);
  const {notice} = card(item);
  const [detail] = mediaSummary({...item, originals: []}, {projectName: () => "Project one"}, {selector});
  assert.equal(notice.textContent, "Read-only. Decisions need a server that supports full Media review.");
  assert.equal(detail.textContent, notice.textContent);
});

test("a card asks for exactly the listed version and digest, and a new target is a new picture", () => {
  const first = card(row([{slot: "take", name: "take.mp4"}])).drawn[0];
  assert.deepEqual(first.pieces.map(piece => [piece.src, piece.video]),
    [[`/v1/web/projects/${selector}/media/r/i/t/file-0?object_version=1&sha256=${"a".repeat(64)}`, true]]);
  assert.deepEqual([first.rate, first.name], [8, "Take 1"]);
  const next = card({...row([{slot: "take", name: "take.mp4"}]), target_id: "t2"}).drawn[0];
  assert.notEqual(first.key, next.key);
});

test("a take that the page cannot draw says where it can be seen", () => {
  const [take, compared] = card(row([{slot: "reference", name: "earlier.mp4"}, {slot: "take", name: "take.mov"}])).drawn[0].pieces;
  assert.deepEqual([take.label, take.src, take.reason], ["New take", null, "This browser does not show files of this format. Download it, or look at it in the Mac app."]);
  assert.deepEqual([compared.label, compared.reason], ["Earlier take", null]);
  const [missing] = card(row([{slot: "reference", name: "earlier.mp4"}])).drawn[0].pieces;
  assert.deepEqual([missing.label, missing.reason], ["New take", "This item came without a separate file of the new take."]);
  assert.match(card(row([])).list.textContent, /No originals are available/);
  assert.match(card({...row([], {}), originals: undefined}).list.textContent, /unavailable or not granted for this project/);
});

test("the step of a clip comes out right when calls or pictures are skipped, times are rounded, or the clip starts again", () => {
  const near = (seen, step) => assert.ok(Math.abs(clipStep(seen) / step - 1) < 0.005, `${clipStep(seen)}, not ${step}`);
  near([[0, 1], [1 / 60, 2], [3 / 60, 4], [6 / 60, 7], [7 / 60, 8]], 1 / 60);
  near([[0, 1], [2 / 60, 3], [4 / 60, 5], [6 / 60, 7]], 1 / 60); // Each second call is skipped.
  near([[0, 1], [2 / 60, 2], [3 / 60, 3], [6 / 60, 4]], 1 / 60); // The decoder skips pictures.
  near([[0, 1], [0.017, 2], [0.033, 3], [0.05, 4], [0.067, 5], [0.083, 6], [0.1, 7]], 1 / 60);
  near([[0.75, 7], [0.875, 8], [0, 9], [0.125, 10]], 1 / 8);
  near([[0, 1], [NaN, NaN], [2 / 30, 4], [3 / 30, 5]], 1 / 30); // Two pictures before the jump to the start, and the first one after it is missed.
  assert.ok(Number.isNaN(clipStep([[0, 1]])) && Number.isNaN(clipStep([[0, 1], [0, 1]])));
});
