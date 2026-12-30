import assert from "node:assert/strict";
import {test} from "node:test";
import {projectSelector} from "./routes.js";
import {R, skip, useRounds, wait} from "./testing/round-page.js";
import {row} from "./testing/take-server.js";

let page, tab, state, bytes;
useRounds(browser => {
  page = browser.page;
  ({tab, state, bytes} = browser);
});

const still = (id, title, disposition) => R.item(id, {title, disposition, files: [R.clipOf(bytes, "sheet.png", "file-" + id)]});
const shown = () => tab.run(() => [...document.querySelectorAll(".card")].map(card => card.dataset.item));
const top = id => tab.run(key => document.querySelector(".card[data-item='" + key + "']").getBoundingClientRect().top, id);

test("simple rounds start at the top in title and ID order, while targeted alerts land on their own item", {skip}, async () => {
  const items = [still("last", "Zebra"), still("b", "Apple", "accepted"), still("a", "Apple", "accepted"),
    still("middle", "Lemon", "accepted"), still("waiting", "Plum")];
  const round = R.round("looks", {type: R.stillType, items});
  await page.openRounds([round], {height: 680});
  assert.deepEqual(await shown(), ["a", "b", "middle", "waiting", "last"]);
  assert.ok(await top("a") >= 0);
  assert.equal(await page.current(), "waiting");
  await page.tap("[data-key='filter:pending']");
  await tab.until("pending only", () => document.querySelectorAll(".card").length === 2);
  assert.deepEqual(await shown(), ["waiting", "last"]);
  await page.key("ArrowDown");
  assert.equal(await page.current(), "last");
  await page.openRounds([round], {hash: "&round=looks&item=middle", height: 680});
  assert.equal(await page.current(), "middle");
  assert.ok(await top("a") < 0 && await top("middle") >= 0);
  await page.openRounds([R.round("empty", {type: R.stillType})]);
  assert.match((await page.texts("#list"))[0], /This review has no items/);
});

test("generic picture slots and oversized cards open directly and load as they scroll into view", {skip}, async () => {
  const type = R.typeOf("generic", {}, {slots: R.stillType.slots});
  const files = Array.from({length: 6}, (_, i) => R.clipOf(bytes, "sheet.png", "tall-" + i, {file: {candidate: i + 1}}));
  const tall = R.item("tall", {title: "Tall", candidates: files.length, files});
  await page.openRounds([R.round("generic", {type, items: [tall, still("first", "First")]})],
    {width: 390, height: 580, isPhone: true});
  assert.deepEqual(await shown(), ["first", "tall"]);
  await tab.run(() => document.querySelector(".card[data-item=tall]").scrollIntoView());
  await tab.until("oversized pictures", () => {
    const card = document.querySelector(".card[data-item=tall]");
    return card.offsetHeight > innerHeight && [...card.querySelectorAll("img")].some(image => image.naturalWidth > 0);
  });
  assert.deepEqual(tab.problems, []);
});

test("non-loop video cards share an accessible scrubber and Space plays the selected comparison", {skip}, async () => {
  const type = R.typeOf("video_compare", {primary_slot_id: "clip"}, {slots: [{id: "clip", label: "Clip", kind: "video"}]});
  const files = [1, 2].map(candidate => R.clipOf(bytes, "take.mp4", "v" + candidate, {file: {candidate}}));
  const item = R.item("two", {title: "Turn", files, candidates: 2});
  await page.openRounds([R.round("compare", {type, items: [item]})]);
  await tab.until("two videos", () => [...document.querySelectorAll(".card video")].filter(node => node.readyState > 0).length === 2);
  const slider = await tab.run(() => {
    const range = document.querySelector(".card [data-playhead]");
    if (!range) return null;
    range.value = 0.25;
    range.dispatchEvent(new Event("input"));
    return [range.disabled, range.ariaLabel, range.getAttribute("aria-valuetext")];
  });
  assert.deepEqual(slider, [false, "Seek in Turn", "0.25 seconds"]);
  await tab.until("synchronized seek", () => [...document.querySelectorAll(".card video")].every(v => v.currentTime === 0.25 && !v.loop));
  await page.key(" ");
  await tab.until("playing both", () => [...document.querySelectorAll(".card video")].every(v => !v.paused));
  await page.key(" ");
  await tab.until("paused both", () => [...document.querySelectorAll(".card video")].every(v => v.paused));
});

test("P starts and pauses all visible looping comparisons with reduced motion", {skip}, async () => {
  const items = [R.pairOf(bytes, 1, 8), R.pairOf(bytes, 2, 8)];
  await page.openRounds([R.round("play", {items})], {height: 1700, reducedMotion: true});
  await page.drawing(4);
  await page.key("p");
  const active = await page.watchClips(610, [0, 1, 2, 3]);
  assert.ok([0, 1, 2, 3].every(i => new Set(active.map(([, frames]) => frames[i])).size > 1));
  await page.key("p");
  await wait(100);
  assert.equal((await page.watchClips(350, [0, 1, 2, 3])).length, 1);
});

test("Reduce Motion still reports visible original and interruption to an opted-in host without granting credit", {skip}, async () => {
  const item = still("image", "Image");
  await page.openRounds([R.round("art", {type: R.stillType, items: [item]})],
    {host: {capabilities: ["media_still"]}, height: 1250, reducedMotion: true});
  await tab.until("visible still", () => window.asked.some(([name, args]) => name === "media_still" && args.state === "shown"));
  await wait(1050);
  const events = () => tab.run(() => window.asked.filter(([name]) => name === "media_still").map(([, args]) => args));
  assert.deepEqual(await events(), [{project_id: R.project, round_id: "art", item_id: "image", target_id: "target-image",
    reference_id: "file-image", revision: "1", version: "1", sha256: item.files[0].sha256, state: "shown"}]);
  await page.key("?");
  await tab.until("inspection interrupted", () => window.asked.at(-1)?.[1].state === "away");
  await page.key("Escape");
  await tab.until("new interval", () => window.asked.at(-1)?.[1].state === "shown");
  assert.deepEqual((await events()).map(event => event.state), ["shown", "away", "shown"]);
});

function projectsRead(_, response, url) {
  const projects = [R.project, "other"].map(id => ({id, selector: projectSelector(id), name: id, tickets_readable: true, revision: "1"}));
  const reply = data => {
    response.writeHead(200, {"content-type": "application/json"}).end(JSON.stringify(data));
    return true;
  };
  if (url.pathname === "/v1/workspace/bootstrap") return reply({data: {projects}, events_covered: true, event_cursor: "frontier"});
  if (url.pathname === "/v1/projects") return reply({data: {projects, has_more: false}});
  const empty = {schema_version: 1, project_id: "other", parent_id: null, rows: [], has_more: false, next_cursor: null};
  if (url.pathname === "/v1/projects/" + projectSelector("other") + "/epics") return reply({data: empty});
  if (url.pathname !== "/v1/workspace" || url.searchParams.get("project_id") !== projectSelector("other")) return false;
  return reply({data: {...empty, open_count: "0", snoozed_count: "0", answered_count: "0", review_type_count: "0", review_count: "0"}});
}

test("switching projects and opening Needs You hide stale review counts and tabs", {skip}, async () => {
  const items = [still("a", "One"), still("b", "Two"), still("c", "Three")];
  state.read = projectsRead;
  try {
    await page.openRounds([R.round("art", {type: R.stillType, items})]);
    await tab.until("one waiting round", () => document.querySelector("#tabs").textContent.includes("Media review (1)"));
    await tab.run(() => { location.hash = "#project=other&tab=epics"; });
    await tab.until("empty second project", () => /No Epics yet/.test(document.querySelector("#list").textContent)
      && !document.querySelector("#tabs").textContent.includes("Media review"));
    await tab.run(() => { location.hash = "#project=project-one&tab=epics"; });
    await tab.until("restored first project", () => document.querySelector("#tabs").textContent.includes("Media review (1)"));
    await page.press("#workspace-nav button", "Needs You");
    await tab.until("global surface", () => !document.querySelector("#tabs button"));
  } finally { state.read = null; }
});

test("a waiting review with no enabled types still counts once and resolved details follow the live list", {skip}, async () => {
  const items = ["Apple", "Banana"].map(id => row(id, [{name: "sheet.png"}], page.clips, {
    title: id, review: {frame_rate: null, suggestion: null, round_title: "Art", candidates: 1}}));
  state.types = "0";
  await page.open(items, {width: 1600, height: 1100});
  assert.ok((await page.texts("#tabs button")).includes("Media review (1)"));
  assert.deepEqual(await page.texts("#status"), ["1 review · 2 items"]);
  await page.press(".take-card .title", "Apple");
  await tab.until("open detail", () => document.querySelector("#detail-body").textContent.includes("Statusopen"));
  state.rows = [];
  state.change();
  await tab.until("resolution", () => document.querySelector("#detail-body").textContent.includes("Statusno longer waits"));
  state.types = "1";
  state.change();
  await tab.until("type with no work", () => [...document.querySelectorAll("#tabs button")].some(node => node.textContent === "Media review"));
});
