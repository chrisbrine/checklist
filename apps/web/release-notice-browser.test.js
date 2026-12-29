/* A tab that is older than the web release says so, offers to load itself again and never does it by itself (CL-1026). The page runs on the stored answers of testing/answer-server.js,
 * whose files have a tag of their own for each release, as at the web edge. */
import assert from "node:assert/strict";
import {after, before, beforeEach, describe, test} from "node:test";
import {AnswerServer, browser, places, skip} from "./testing/answer-server.js";
import {Tab, wait} from "./testing/browser.js";

const agents = "/v1/agents/roster?limit&view", updated = /Checklist was updated/;

describe("an old tab", {skip, concurrency: 1}, () => {
  let server, tab;
  const notice = () => tab.run(() => document.querySelector(".release-notice")?.innerText.replace(/\s+/g, " ") ?? null);
  const status = () => tab.run(() => document.getElementById("status").textContent);
  const press = name => tab.run(name => document.querySelector(`[data-key="${name}"]`).click(), name);
  const isLoaded = () => tab.run(() => performance.getEntriesByType("navigation").length && window.wasHere !== true);
  async function until(what, isRight) {
    for (let tries = 0; tries < 160; tries += 1) { if (await isRight()) return; await wait(50); }
    throw new Error(`Timed out waiting for ${what}: ${await tab.run(() => document.body.innerText)}`);
  }

  before(async () => { server = await new AnswerServer("agents").open(); tab = await Tab.open(browser); });
  after(async () => { await tab.close(); server.close(); });
  beforeEach(async () => {
    Object.assign(server, {bad: null, fault: "unreadable", release: "release-1", session: "A", refusesAccess: false, asked: [], files: []});
    for (const stream of server.streams) stream.destroy();
    await tab.send("Page.navigate", {url: "about:blank"});
    await tab.send("Page.navigate", {url: `${server.address}#${places.agents}`});
    await until("the page", () => server.streams.size === 1);
    await until("its rows", () => tab.run(() => document.getElementById("list").innerText.includes("Other Project Worker")));
    await tab.run(() => { window.wasHere = true; });
    server.files = [];
  });

  test("notices it when it cannot read an answer, asks once a minute at most and keeps the old rows", async () => {
    Object.assign(server, {bad: agents, release: "release-2"});
    server.change("agents", "project-identity");
    await until("the notice", async () => updated.test(await notice()));
    assert.equal(await notice(), "Checklist was updated. Reload this page to use the new version. Reload");
    assert.match(await tab.run(() => document.getElementById("list").innerText), /Other Project Worker/);
    assert.deepEqual(server.files, ["HEAD /checklist_web_core_bg.wasm"]);
    await wait(1500);
    assert.equal(await isLoaded(), false, "it never loads itself again by itself");
    await press("release:reload");
    await until("the new page", isLoaded);
  });

  test("says nothing when only an answer is bad or only the rules of the edge are new, and asks no more often than once a minute", async () => {
    server.bad = agents;
    server.change("agents", "project-identity");
    await until("three tries", () => server.asked.filter(one => one === agents).length > 3);
    assert.deepEqual([await notice(), server.files], [null, ["HEAD /checklist_web_core_bg.wasm"]]);
  });

  test("after a release has ended its session it says that instead of asking for access", async () => {
    Object.assign(server, {refusesAccess: true, release: "release-2"});
    for (const stream of server.streams) stream.end();
    await until("the notice", async () => updated.test(await notice()));
    assert.deepEqual([await status(), await tab.run(() => document.getElementById("list").innerText)], ["", ""], "everything of the session is gone at once");
  });

  test("a session that ended without a release asks for access as before, also when nobody can tell", async () => {
    for (const release of ["release-1", null]) {
      Object.assign(server, {refusesAccess: true, release});
      for (const stream of server.streams) stream.end();
      await until("the old words", async () => /access is required/.test(await status()));
      await until("the question", () => server.files.length > 0);
      await wait(200);
      assert.deepEqual([await notice(), await status()], [null, "Checklist access is required. Use Refresh after signing in."]);
    }
  });

  test("a session that ends later for another reason says so beside the notice", async () => {
    Object.assign(server, {bad: agents, release: "release-2"});
    server.change("agents", "project-identity");
    await until("the notice", async () => updated.test(await notice()));
    server.refusesAccess = true;
    for (const stream of server.streams) stream.end();
    await until("the words about the access", async () => /access is required/.test(await status()));
    await wait(200);
    assert.deepEqual([updated.test(await notice()), await status()], [true, "Checklist access is required. Use Refresh after signing in."]);
  });

  test("begins a session of another gateway with old files, and notices it then", async () => {
    server.session = "E";
    await tab.run(() => document.getElementById("refresh").click());
    await until("the question", () => server.files.length === 1);
    assert.equal(await notice(), null);
    Object.assign(server, {session: "I", release: "release-2"});
    await tab.run(() => document.getElementById("refresh").click());
    await until("the notice", async () => updated.test(await notice()));
  });

  test("the first press says what a reload costs while there is unsent text, and the text stays", async () => {
    await tab.run(() => { const field = document.createElement("textarea"); field.id = "words"; field.value = "Half a sentence"; document.getElementById("main").append(field); field.focus(); });
    Object.assign(server, {bad: agents, release: "release-2"});
    server.change("agents", "project-identity");
    await until("the notice", async () => updated.test(await notice()));
    assert.deepEqual(await tab.run(() => [document.activeElement.id, document.getElementById("words").value]), ["words", "Half a sentence"], "the reader goes on writing");
    await press("release:reload");
    assert.equal(await notice(), "Checklist was updated. Reloading loses the text that you have not sent yet. Send or copy it first. Reload anyway");
    await wait(300);
    assert.deepEqual([await isLoaded(), await tab.run(() => document.getElementById("words").value)], [false, "Half a sentence"]);
    await press("release:reload");
    await until("the new page", isLoaded);
  });

  test("the notice covers nothing and stays inside a narrow page", async () => {
    Object.assign(server, {bad: agents, release: "release-2"});
    server.change("agents", "project-identity");
    await until("the notice", async () => updated.test(await notice()));
    for (const [width, height] of [[1280, 900], [900, 650], [390, 800], [320, 640]]) {
      await tab.send("Emulation.setDeviceMetricsOverride", {width, height, deviceScaleFactor: 1, mobile: false});
      await wait(150);
      const seen = await tab.run(() => { const at = id => document.querySelector(id).getBoundingClientRect(), bar = at(".topbar"), main = at("#main"), box = at(".release-notice");
        return {below: main.top >= bar.bottom - 1, inside: box.left >= 0 && box.right <= innerWidth && box.bottom <= bar.bottom + 1, wide: document.documentElement.scrollWidth <= innerWidth, whole: main.bottom <= innerHeight + 1 || innerWidth < 1100}; });
      assert.deepEqual(seen, {below: true, inside: true, wide: true, whole: true}, `${width} × ${height}`);
      if (process.env.CHECKLIST_SHOTS) (await import("node:fs")).writeFileSync(`${process.env.CHECKLIST_SHOTS}/notice-${width}.png`, await tab.picture());
    }
    await tab.send("Emulation.setDeviceMetricsOverride", {width: 1280, height: 900, deviceScaleFactor: 1, mobile: false});
  });

  test("the browser reported no error", () => assert.deepEqual(tab.problems, []));
});
