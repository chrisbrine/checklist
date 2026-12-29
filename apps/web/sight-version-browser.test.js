import assert from "node:assert/strict";
import {afterEach, test} from "node:test";
import {R, skip, wait} from "./testing/round-page.js";
import {RoundReads} from "./testing/round-server.js";
import {ask, look, players, useStrip} from "./testing/strip.js";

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
