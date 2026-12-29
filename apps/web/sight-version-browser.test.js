import assert from "node:assert/strict";
import {afterEach, test} from "node:test";
import {R, skip, wait} from "./testing/round-page.js";
import {RoundReads} from "./testing/round-server.js";
import {ask, agrees, look, players, useStrip} from "./testing/strip.js";

/* CL-1023: the strip decides one version of a take. It may do so only while the page shows this version, not the one before. An agent publishes a new version into the
 * open round, and one read of the page takes long or fails: that of Details, or that of the eight directions. */
let page, tab, clip, open;
useStrip(made => { ({page, tab, clip, open} = made); });
afterEach(() => { if (page) page.state.read = null; });
const isDetails = ({pathname}) => pathname.endsWith("/items/t00");
const isGroup = ({pathname, searchParams}) => pathname.endsWith("/items") && Buffer.from(searchParams.get("filter") ?? "", "base64url").toString().includes("same_as");

/** Holds the wanted reads, or refuses them. The function that it gives back ends that and answers what was held. */
function stop(wanted, way) {
  const held = [], {state} = page;
  state.read = (_, response, url) => {
    if (!wanted(url)) return false;
    if (way === "failed") response.writeHead(503).end();
    else held.push([response, url]);
    return true;
  };
  return () => {
    state.read = null;
    for (const [response, url] of held) {
      const {status, body} = new RoundReads(state).answer(url);
      response.writeHead(status, {"content-type": "application/json", "cache-control": "no-store"}).end(JSON.stringify(body));
    }
  };
}

function publish(round, item) {
  const one = round.items.find(({id}) => id === item);
  Object.assign(one, {target: `target-${item}-new`, revision: 2, files: [R.file("take.mp4", clip, {id: `new-${item}`})]});
  page.change();
}

const strip = () => tab.run(() => ({selected: window.strip.selected, decides: window.strip.decides()}));
const isNew = () => tab.until("the strip of the new version", () => window.strip.selected === "t00,target-t00-new");
const opens = what => tab.until(what, () => window.strip.selected === "t00,target-t00-new" && window.strip.decides() === "t00");

for (const width of [700, 1280]) {
  for (const way of ["held", "failed"]) {
    test(`Details of the version before locks the strip while its read is ${way} (${width} px)`, {skip}, async () => {
      const round = players(clip, 9);
      await open(round, {width, height: 800});
      await tab.run(() => document.querySelector('[data-key="item:t00"]').click());
      await tab.until("the facts in Details", () => document.querySelector("#detail-body .state"));
      await wait(400);
      assert.equal((await strip()).decides, "t00", "Details of the version of the strip");
      const goOn = stop(isDetails, way);
      publish(round, "t00");
      await isNew();
      for (let time = 0; time < 5; time += 1) {
        assert.equal((await strip()).decides, null, `Details still shows the version before, after ${time * 200} ms`);
        await wait(200);
      }
      assert.equal(await tab.run(() => window.strip.state), way === "held" ? "loading" : "away", `Details ${way} reports honest state without false off-screen copy`);
      goOn();
      await opens("the new version in Details");
      assert.equal(await tab.run(() => document.getElementById("shell").dataset.view), "detail", "nobody had to close Details");
    });

    test(`Show leads out of Details while its read is ${way} (${width} px)`, {skip}, async () => {
      const round = players(clip, 9);
      await open(round, {width, height: 800});
      await tab.run(() => document.querySelector('[data-key="item:t00"]').click());
      await tab.until("the facts in Details", () => document.querySelector("#detail-body .state"));
      const goOn = stop(isDetails, way);
      publish(round, "t00");
      await isNew();
      await ask(tab, "show");
      await opens("the card of the new version");
      assert.equal(await tab.run(() => document.getElementById("shell").dataset.view), "list");
      goOn();
    });
  }
}

for (const way of ["held", "failed"]) {
  test(`a direction that still shows the version before locks the strip while the read of its group is ${way}`, {skip}, async () => {
    const compass = ["N", "NE", "E", "SE", "S", "SW", "W", "NW"];
    const round = players(clip, 8, at => ({facts: {character: "Juniper", animation_label: "Jump", direction: compass[at], take: 1}}));
    await open(round, {hash: "&view=directions", width: 1000, height: 900});
    await tab.until("the first direction in the strip", () => window.strip.decides() === "t00");
    const goOn = stop(isGroup, way);
    publish(round, "t00");
    await wait(700);
    // The owner looks at another direction and comes back, so the page is drawn again.
    for (const item of ["t01", "t00"]) await tab.run(id => document.querySelector(`.cell-press[data-item="${id}"]`).click(), item);
    await wait(600);
    const {selected, decides} = await strip(), {marked} = await look(tab);
    assert.equal(marked, "t00");
    assert.deepEqual([selected, decides], ["t00,target-t00-new", null], "the picture is still that of the version before");
    await ask(tab, "show");
    await opens("the new version after Show");
    goOn();
  });
}

for (const [way, hasDetails] of [["held", true], ["held", false], ["failed", false]]) {
  test(`another round locks the strip at once, while its read is ${way}${hasDetails ? ", from Details" : ""}`, {skip}, async () => {
    const next = {...players(clip, 6), id: "second", title: "The next round"};
    next.items = next.items.map(item => ({...item, id: `s${item.id}`, title: `Next ${item.title}`}));
    await open([players(clip, 9), next], {width: 1280, height: 800});
    if (hasDetails) {
      await tab.run(() => document.querySelector('[data-key="item:t00"]').click());
      await tab.until("the facts in Details", () => document.querySelector("#detail-body .state"));
    }
    await tab.until("the take of the first round", () => window.strip.decides() === "t00");
    const goOn = stop(({pathname}) => pathname.includes("/rounds/second"), way);
    // So the app opens the next round.
    await tab.run(() => {
      history.replaceState(null, "", `#${new URLSearchParams({project: "project-one", tab: "media", round: "second"})}`);
      window.dispatchEvent(new HashChangeEvent("hashchange"));
    });
    for (let time = 0; time < 4; time += 1) {
      await wait(150);
      assert.equal((await strip()).decides, null, `the take of the round before, after ${(time + 1) * 150} ms`);
    }
    goOn();
    await tab.until("the first take of the next round", () => window.strip.decides() === "st00");
  });
}

/* V3: when the current take actually leaves the round, choose the visible one by the same rule as after a scroll —
 * never when it is still in the round (hidden by a filter or on an unloaded page), and never ahead of the app's step after a decision. */
test("when the current take leaves the round and what stays fits without scrolling, the visible take is chosen", {skip}, async () => {
  const round = players(clip, 2);
  await open(round, {width: 1280, height: 800});
  await agrees(tab, "initial take", "t00");
  round.items.shift();
  page.change();
  await tab.until("t00 removed", () => !document.querySelector('.card[data-item="t00"]'));
  assert.ok(await tab.run(() => document.getElementById("main").scrollHeight <= document.getElementById("main").clientHeight + 2), "remaining take fits without scrolling");
  await tab.until("t01 chosen without scrolling", () => window.strip.decides() === "t01");
  await agrees(tab, "remaining take after t00 left", "t01");
});

test("when the take in Details leaves a short round, Back chooses the visible take without scrolling", {skip}, async () => {
  const round = players(clip, 2);
  await open(round, {width: 1280, height: 800});
  await tab.run(() => document.querySelector('[data-key="item:t00"]').click());
  await tab.until("Details of t00", () => document.querySelector("#detail-body .state"));
  await wait(300);
  round.items.shift();
  page.change();
  await tab.until("t00 gone from list", () => !document.querySelector('.card[data-item="t00"]'));
  await wait(500);
  const beside = await look(tab);
  assert.deepEqual([beside.marked, beside.selected, beside.decides], [null, null, null], "nothing chosen while Details is open");
  await tab.run(() => document.getElementById("back").click());
  await tab.until("t01 chosen after Back", () => window.strip.decides() === "t01");
  await agrees(tab, "after Back", "t01");
});

test("when the current take leaves the round under a filter, the visible take is chosen", {skip}, async () => {
  const round = players(clip, 3);
  await open(round, {width: 1280, height: 800});
  await tab.run(() => document.querySelector('[data-key="filter:pending"]').click());
  await tab.until("Waiting filter on", () => document.querySelector('[data-key="filter:pending"][aria-pressed="true"]'));
  await agrees(tab, "initial waiting take", "t00");
  round.items.shift();
  page.change();
  await tab.until("t01 chosen under Waiting filter", () => window.strip.decides() === "t01");
  await agrees(tab, "remaining waiting take", "t01");
});

test("a take hidden by a filter or pushed to an unloaded page is not replaced automatically", {skip}, async () => {
  // Trap 1: hidden by filter "Waiting" (still in the round, not gone).
  const filtered = players(clip, 3);
  await open(filtered, {width: 1280, height: 800});
  await tab.run(() => document.querySelector('[data-key="filter:pending"]').click());
  await tab.until("Waiting filter on", () => document.querySelector('[data-key="filter:pending"][aria-pressed="true"]'));
  await agrees(tab, "t00 before external decision", "t00");
  Object.assign(filtered.items[0], {disposition: "accepted", advice: [], decision: {disposition: "accepted", candidate: 1, note: "", decided_at: R.time(), current: true}, revision: 2});
  page.change();
  await tab.until("t00 hidden by filter", () => !document.querySelector('.card[data-item="t00"]'));
  await wait(600);
  const hidden = await look(tab);
  assert.deepEqual([hidden.marked, hidden.selected, hidden.decides], [null, null, null], "filter-hidden take must not auto-select another");

  // Trap 2: pushed to an unloaded page (still in the round, matches filter).
  const paged = players(clip, 4);
  await open(paged, {width: 1280, height: 800, state: {pageRows: 2}});
  await agrees(tab, "t00 selected on page 1", "t00");
  paged.items.unshift(...players(clip, 2).items.map((item, at) => ({...item, id: `n${at}`, title: `New ${at}`})));
  page.change();
  await tab.until("t00 pushed off page 1", () => !document.querySelector('.card[data-item="t00"]'));
  await wait(600);
  const unloaded = await look(tab);
  assert.deepEqual([unloaded.marked, unloaded.selected, unloaded.decides], [null, null, null], "unloaded-page take must not auto-select another");
});

test("after a decision with the Waiting filter, the app's own step still comes first", {skip}, async () => {
  const round = players(clip, 3);
  await open(round, {width: 1280, height: 800});
  await tab.run(() => document.querySelector('[data-key="filter:pending"]').click());
  await tab.until("Waiting filter on", () => document.querySelector('[data-key="filter:pending"][aria-pressed="true"]'));
  await agrees(tab, "t00 before decision", "t00");
  Object.assign(round.items[0], {disposition: "accepted", advice: [], decision: {disposition: "accepted", candidate: 1, note: "", decided_at: R.time(), current: true}, revision: 2});
  page.change();
  await tab.until("t00 left Waiting rows", () => !document.querySelector('.card[data-item="t00"]'));
  await wait(500);
  const beforeMove = await look(tab);
  assert.deepEqual([beforeMove.marked, beforeMove.selected, beforeMove.decides], [null, null, null], "must wait for the app's move(1)");
  await tab.run(() => window.__checklistPage.move(1));
  await tab.until("app step chooses t01", () => window.strip.decides() === "t01");
  await agrees(tab, "app step landed on t01, not skipped to t02", "t01");
});
