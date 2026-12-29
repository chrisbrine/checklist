/* One list that a page cannot read costs only its own part (CL-1026). The page opens and follows the changes of all others. The list is read again by itself, no change is
 * lost with it, and it never looks current while it is old. The server and the page are those of testing/live-model.js. */
import assert from "node:assert/strict";
import {describe, test} from "node:test";
import {host, useHost} from "./host.js";
import {lists, model} from "./testing/live-model.js";

const all = Object.keys(lists), others = name => all.filter(one => one !== name);
const kinds = ["unreadable", "broken", "refused", "hangs"];

describe("a first list that fails holds back neither the others nor their changes", () => {
  for (const kind of kinds) {
    for (const name of all) {
      test(`${name} is ${kind}`, async t => {
        const {server, app, later, shown, said, hidden, start} = model(t);
        server.faults[name] = kind;
        await start();
        await later(kind === "hangs" ? 7500 : 100); // Half of the deadline of a read.
        assert.equal(server.streams, 1, "the page follows live changes");
        if (kind === "hangs") await later(7500 + (name === "detail" ? 7500 : 0));
        assert.ok(said()[name], "the list says what is wrong");
        assert.deepEqual(others(name).map(one => [shown()[one], said()[one]]), others(name).map(() => [1, null]));
        if (kind === "hangs") server.faults[name] = "broken"; // A list that hangs again holds up the round that it is in, as before.
        await later(10000);
        for (const one of others(name)) server.change(one);
        await later(1000);
        assert.deepEqual(others(name).map(one => shown()[one]), others(name).map(() => 2), "the others follow");
        assert.deepEqual(hidden(), []);
        if (name !== "detail" && kind === "unreadable") assert.equal(app.text, "", "only the list itself says it");
      });
    }
  }
});

describe("a list that failed shows the newest state afterwards, without a press", () => {
  for (const kind of ["unreadable", "broken"]) {
    for (const [when, wait] of [["soon", 1500], ["after the quick tries", 40000]]) {
      test(`${kind}, well again ${when}`, async t => {
        const {server, app, later, shown, said, hidden, start} = model(t);
        server.faults.rules = kind;
        await start();
        server.change("rules");
        await later(wait);
        server.change("rules");
        await later(1000);
        assert.deepEqual(hidden(), [], "an old list says so");
        server.faults.rules = null; // Nothing announces it: the stream stays, and nothing changes.
        await later(61000);
        assert.deepEqual([shown().rules, said().rules, app.text, app.isStale], [3, null, "", false]);
      });
    }
  }
});

test("a page of a desktop app opens in time although nothing answers, and asks no server for its stream", async t => {
  const prior = host();
  t.after(() => useHost(prior));
  const {server, later, shown, start} = model(t);
  // The app gives the stream itself. The answers come over its bridge.
  useHost({kind: "desktop", openSession: async () => null, fetch: (path, init) => globalThis.fetch(path, init)});
  server.faults = {rules: "hangs", words: "hangs", detail: "hangs"};
  await start();
  await later(7000);
  assert.equal(server.streams, 0);
  await later(600);
  assert.equal(server.streams, 1, "after half of the deadline, before the app gives the page up");
  server.faults = {};
  await later(30000);
  assert.deepEqual(shown(), {rules: 1, words: 1, detail: 1});
});

test("a change that comes while the read is under way marks the list again, whichever arrives first", async t => {
  const {server, later, shown, start, workspace} = model(t);
  server.delays.rules = 400;
  await start(); // The server has made the first answer, and it is still under way.
  server.change("rules");
  await later(1500);
  assert.equal(shown().rules, 2, "the change before the stream began");
  server.change("rules");
  await later(300); // The answer with 3 is under way.
  server.change("rules");
  await later(300);
  assert.equal(shown().rules, 3, "the older answer arrives after the event of the newer change");
  await later(1000);
  assert.deepEqual([shown().rules, workspace.frontier.applied], [4, server.cursor]);
});

test("the read that a list was owed gets the same care: a change during it is read too", async t => {
  const {server, later, shown, hidden, start} = model(t);
  server.faults.rules = "unreadable";
  await start();
  server.change("rules");
  await later(200);
  assert.deepEqual([shown().rules, hidden()], [undefined, []]);
  Object.assign(server, {faults: {}, delays: {rules: 400}});
  await later(1000); // The next quick try is under way with 2.
  const before = server.count("rules");
  server.change("rules");
  await later(300);
  assert.equal(shown().rules, 2);
  await later(1000);
  assert.deepEqual([shown().rules, server.count("rules")], [3, before + 1]);
});

test("an answer from before cannot come back: no tag for what could not be read, and 304 only for the state of now", async t => {
  const {server, later, shown, said, start} = model(t), tag = () => server.tags.filter(([name]) => name === "rules").at(-1)[1];
  await start();
  server.faults.rules = "broken";
  server.change("rules");
  await later(500);
  assert.deepEqual([shown().rules, Boolean(said().rules)], [1, true]);
  server.faults = {};
  await later(2000);
  assert.deepEqual([shown().rules, tag()], [2, '"rules-1"'], "the tag of the shown rows brings the new ones");
  server.faults.rules = "unreadable";
  server.change("rules");
  await later(500);
  server.faults = {}; // The server is repaired, and the data and so the tag stay as they are.
  await later(2000);
  assert.deepEqual([shown().rules, said().rules, tag()], [3, null, null]);
});

test("a new stream goes on behind the last change, brings nothing twice and asks once more for the list that rests", async t => {
  const {server, later, shown, start, workspace} = model(t);
  server.faults.rules = "unreadable";
  await start();
  for (const name of ["words", "rules", "detail", "words"]) { server.change(name); await later(5000); }
  assert.equal(workspace.frontier.applied, server.cursor, "the others are current, and the list is owed a whole read");
  const asked = server.asked.length;
  server.endStreams();
  await later(1500);
  assert.deepEqual(server.asked.slice(asked), ["events", "rules", "words"], "the page of the list that rests");
  Object.assign(server, {faults: {}, hasEvents: false});
  server.endStreams();
  server.change("rules");
  server.change("words");
  await later(5000);
  server.hasEvents = true;
  await later(12000);
  assert.deepEqual(shown(), {rules: server.versions.rules, words: server.versions.words, detail: 2});
});

/** How often the page asks for a list in so many seconds. */
const askedIn = async ({server, later}, name, seconds) => { const before = server.count(name); await later(seconds * 1000); return server.count(name) - before; };

test("four quick tries, then once a minute, and at once when its answer can have become another one", async t => {
  const page = model(t), {server, workspace, start} = page;
  server.faults.detail = "unreadable";
  await start();
  assert.equal(server.count("detail"), 1);
  assert.equal(await askedIn(page, "detail", 8), 3, "after 1, 3 and 7 seconds");
  assert.equal(await askedIn(page, "detail", 58), 0);
  assert.equal(await askedIn(page, "detail", 10), 1, "after a minute");
  server.change("rules");
  assert.equal(await askedIn(page, "detail", 1), 0, "a change of something else");
  server.change("detail");
  assert.equal(await askedIn(page, "detail", 1), 1, "a change of the list");
  server.endStreams();
  assert.equal(await askedIn(page, "detail", 2), 1, "a new stream");
  workspace.recheck();
  assert.equal(await askedIn(page, "detail", 0.5), 1, "the page is shown again");
});

test("a list whose reads break is asked no more often than before, however many changes come", async t => {
  const page = model(t), {server, later, start} = page;
  await start();
  server.faults.detail = "broken";
  server.change("detail");
  await later(20000);
  const before = server.count("detail");
  for (let second = 0; second < 60; second += 1) { server.change("detail"); server.change("words"); await later(1000); }
  assert.ok(server.count("detail") - before <= 7, `${server.count("detail") - before} in a minute with 60 changes`);
  assert.equal(page.shown().words, server.versions.words, "the others follow in the meantime");
});

test("a server that is away: the message and the pauses as before, and no request more", async t => {
  const page = model(t), {server, app, later, start} = page;
  server.faults = {rules: "broken", words: "broken", detail: "broken"};
  await start();
  await later(36000);
  assert.deepEqual([server.count("rules"), server.count("detail"), server.count("events")], [7, 0, 0], "after 0, 1, 3, 7, 15, 25 and 35 seconds, and no stream");
  assert.deepEqual([app.text, app.isStale], ["Checklist is temporarily unavailable. Retrying…", true]);
  server.faults = {};
  await later(10000);
  assert.deepEqual([page.shown(), app.text, app.isStale, server.streams], [{rules: 1, words: 1, detail: 1}, "", false, 1]);
  // The same while the page is open. What the change touches is tried again every ten seconds at most, and the page says that nothing works.
  server.isDown = true;
  server.change("rules");
  assert.ok(await askedIn(page, "rules", 60) <= 9);
  assert.match(app.text, /temporarily unavailable/);
  server.isDown = false;
  await later(10000);
  assert.deepEqual([page.shown().rules, app.text, app.isStale], [2, "", false]);
});

test("nothing that works says Connected over a list that is old", async t => {
  const {server, app, later, start} = model(t);
  await start();
  server.faults.detail = "unreadable";
  server.change("detail");
  await later(20000);
  assert.equal(app.isStale, true);
  server.endStreams();
  server.change("words");
  await later(3000);
  assert.deepEqual([app.text === "Connected", app.isStale], [false, true]);
  server.faults = {};
  server.endStreams();
  await later(3000);
  assert.deepEqual([app.text, app.isStale], ["Connected", false]);
});

test("a definite refusal rests until the reader goes on, and only its own list", async t => {
  const page = model(t), {server, later, workspace, start} = page;
  server.faults.detail = "refused";
  await start();
  assert.equal(await askedIn(page, "detail", 120), 0);
  server.endStreams();
  assert.equal(await askedIn(page, "detail", 5), 0, "a new stream is no reason");
  server.change("rules");
  await later(1000);
  assert.equal(page.shown().rules, 2);
  server.faults = {};
  workspace.resumeView();
  await later(500);
  assert.deepEqual([page.shown().detail, page.said().detail], [1, null]);
});

test("a refusal of access ends the page at once, also in the middle of retries", async t => {
  const {server, app, later, start} = model(t);
  server.faults.rules = "unreadable";
  await start();
  server.refusesAccess = true;
  server.change("words");
  await later(1000);
  assert.deepEqual([app.wiped, server.streams], ["Checklist access is required.", 0]);
  const {length} = server.asked;
  await later(120000);
  assert.equal(server.asked.length, length, "nothing is asked any more");
});

test("a reader who goes on while the first list is under way gets live changes too", async t => {
  const {server, app, later, shown, start} = model(t);
  server.delays.rules = 2000;
  await start();
  void app.main.load("enter").catch(() => {}); // Another load takes the place of the first one.
  await later(5000);
  assert.equal(server.streams, 1);
  server.change("words");
  await later(3000);
  assert.deepEqual([shown().rules, shown().words], [1, 2]);
});

/** The same numbers for the same seed. */
function dice(seed) {
  let state = seed;
  return sides => { state = (state * 1103515245 + 12345) % 2147483648; return Math.floor((state / 2147483648) * sides); };
}

/** Changes, faults, cut streams and presses in an order of their own. */
async function wander({server, workspace, later, shown, said, hidden, start}, roll) {
  const log = [], steps = {
    change: name => server.change(name), "two changes": name => { server.change(name); server.change(name); },
    fault: name => { server.faults[name] = ["unreadable", "broken", "unreadable", "refused"][roll(4)]; }, well: name => { server.faults[name] = null; },
    slow: name => { server.delays[name] = roll(900); }, "new stream": () => server.endStreams(),
    "no stream": () => { server.hasEvents = !server.hasEvents; if (!server.hasEvents) server.endStreams(); },
    recheck: () => workspace.recheck(), "goes on": () => workspace.resumeView(),
  }, kindsOfStep = [...Object.keys(steps), "change", "change", "well"];
  if (roll(2)) server.faults[all[roll(3)]] = kinds[roll(3)];
  await start();
  for (let step = 0; step < 25; step += 1) {
    const which = kindsOfStep[roll(kindsOfStep.length)], name = all[roll(3)];
    steps[which](name);
    log.push(`${which} ${name}`);
    await later(roll(3) ? roll(1500) : roll(30000));
    if (roll(3) || !server.streams) continue;
    await later(3500); // Whatever is under way ends.
    if (server.streams) assert.deepEqual(hidden(), [], `an old list looks current after ${log.join(", ")}: ${JSON.stringify([server.versions, shown(), said(), server.faults])}`);
  }
  return log.join(", ");
}

describe("in any order of changes, faults and cut streams no old list looks current, and in the end all are right", {concurrency: 1}, () => {
  for (let seed = 1; seed <= 30; seed += 1) {
    test(`order ${seed}`, async t => {
      const page = model(t), {server, app, workspace, later, shown, said} = page, log = await wander(page, dice(seed * 7919));
      Object.assign(server, {faults: {}, delays: {}, hasEvents: true});
      workspace.resumeView(); // For what was refused.
      await later(75000);
      assert.deepEqual([shown(), Object.values(said()).filter(Boolean), app.isStale], [server.versions, [], false], log);
    });
  }
});
