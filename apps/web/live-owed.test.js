/* What a list is owed after a failure, and what ends that (CL-1026): failures that come together, and faults that the review found possible. The page and its server are those of
 * testing/live-model.js. */
import assert from "node:assert/strict";
import {describe, test} from "node:test";
import {TemporaryReadFailure} from "./read.js";
import {model} from "./testing/live-model.js";

/** How often the page asks for a list in so many seconds, with something else each second. */
async function askedIn({server, later}, name, seconds, each = () => {}) {
  const before = server.count(name);
  for (let second = 0; second < seconds; second += 1) { each(); await later(1000); }
  return server.count(name) - before;
}

/** Another list of the reader takes the place of the first part, as `go` of app.js does it. */
function go({app}, own) {
  app.main.own = own;
  app.onViewChanged(true);
  void app.main.load("enter").then(result => { if (result instanceof Error) app.onFailed(result); }, () => {});
}

test("a list that failed gets a whole read, never the update of the one row that changed last", async t => {
  const page = model(t), {server, app, later, shown, said, start} = page;
  app.main.own = ["rows"];
  let updates = 0;
  app.main.applyDeltas = async () => { updates += 1; return true; };
  await start();
  server.change("rows", ["ticket"]);
  await later(1000);
  assert.deepEqual([updates, server.count("rows")], [1, 1], "a healthy list takes the row alone");
  server.faults.rows = "unreadable";
  server.change("rows"); // Nobody says which rows this was about.
  await later(20000);
  assert.ok(said().rows);
  server.faults = {};
  server.change("rows", ["ticket"]);
  await later(1000);
  assert.deepEqual([updates, shown().rows, said().rows], [1, server.versions.rows, null]);
});

describe("projects and a list change together", () => {
  for (const [name, after] of [["the stream goes on", () => {}], ["the stream begins anew", server => server.endStreams()]]) {
    test(`the read for the new projects fails, and ${name}`, async t => {
      const {server, app, later, shown, said, start} = model(t), read = app.applyProjects;
      await start();
      // The read of the round has worked when the one for the new projects begins, and then the server has trouble.
      app.applyProjects = () => { server.faults.rules = "broken"; app.applyProjects = read; return read(); };
      server.change("rules");
      server.change("projects");
      await later(700);
      assert.ok(said().rules);
      server.faults = {};
      after(server);
      await later(10000);
      assert.deepEqual([shown().rules, said().rules, app.isStale], [2, null, false], "the list is read again by itself");
    });
  }

  test("a detail that fails for the new projects is owed itself, and not the list", async t => {
    const page = model(t), {server, app, later, shown, said, start} = page;
    await start();
    Object.assign(app.main, {page: {kind: "tickets"}, selection: {}, render() {}});
    Object.assign(app.detail, {view: {project: "project"}, repaint() {}});
    app.applyProjects = projects => { app.state.projects = projects; return true; };
    server.projects = [{id: "project", name: "Project", archived: true}];
    server.faults.detail = "broken";
    server.change("projects");
    await later(500);
    assert.ok(said().detail);
    server.faults = {};
    assert.equal(await askedIn(page, "rules", 10), 0);
    assert.deepEqual([shown().detail, said().detail], [1, null]);
  });
});

test("a refused list hides no other failure of its part: the broken one is read again by itself, and then the refused one rests", async t => {
  const page = model(t), {server, later, shown, said, start} = page;
  server.faults = {rules: "refused", words: "broken"};
  await start();
  await later(9000);
  server.faults.words = null; // Nothing announces it.
  await later(61000);
  assert.deepEqual([shown().words, said().words], [1, null]);
  assert.equal(await askedIn(page, "rules", 120), 0);
});

test("a server that refuses one list is there, also when it can answer no other", async t => {
  const {server, later, start} = model(t);
  server.faults = {rules: "refused", words: "broken", detail: "broken"};
  await start();
  await later(500);
  assert.equal(server.streams, 1, "the page follows live changes");
});

test("two broken lists get the same pause as one, whichever of them changes", async t => {
  const page = model(t), {server, start} = page;
  await start();
  server.faults = {rules: "broken", words: "broken"};
  server.change("rules");
  const asked = await askedIn(page, "rules", 300, () => server.change("words"));
  assert.ok(asked <= 34, `${asked} in five minutes with a change each second`);
  server.faults.detail = "broken"; // Now nothing at all can be read.
  assert.ok(await askedIn(page, "words", 60, () => server.change("words")) <= 8);
});

test("the words about the stream go when it is back, also while a refused list rests", async t => {
  const {server, app, later, start} = model(t);
  server.faults.detail = "refused";
  await start();
  await later(2000);
  server.isDown = true;
  server.endStreams();
  await later(3000);
  assert.match(app.text, /Live updates are temporarily unavailable/);
  server.isDown = false;
  await later(15000);
  assert.deepEqual([server.streams, app.text, app.isStale], [1, "", true], "the page is still not whole");
});

test("a read that works says nothing about a stream that is away", async t => {
  const {server, app, later, said, start} = model(t), texts = [], {status} = app;
  server.faults.detail = "unreadable";
  await start();
  app.status = (text, isStale) => { texts.push(text); status(text, isStale); };
  server.hasEvents = false;
  server.endStreams();
  await later(12000); // The quick tries are over, and the stream was tried again too.
  server.faults = {};
  await later(61000);
  assert.deepEqual([said().detail, texts.includes("Connected")], [null, false]);
  server.hasEvents = true;
  await later(35000);
  assert.deepEqual([server.streams, app.text], [1, "Connected"]);
});

test("a list that the reader left is owed nothing any more", async t => {
  const page = model(t), {server, later, start} = page;
  server.faults.rules = "unreadable";
  await start();
  await later(500);
  const before = server.count("words");
  go(page, ["words"]);
  await later(70000);
  assert.equal(server.count("words") - before, 1, "the new list is read once, and not again for the old one");
});

test("a change whose read was stopped and that no other read took over is read again", async t => {
  const {server, app, later, shown, start} = model(t);
  await start();
  server.delays.rules = 400;
  server.change("rules");
  await later(300); // Its read is under way.
  app.main.abort();
  server.delays = {};
  await later(2000);
  assert.deepEqual([shown().rules, app.isStale], [2, false]);
});

test("a refusal of access ends the pauses of all lists", async t => {
  const {server, app, workspace, later, start} = model(t);
  server.faults = {rules: "unreadable", detail: "unreadable"};
  await start();
  await later(9000); // Both wait for their minute.
  let reads = 0;
  app.main.load = app.detail.load = async () => { reads += 1; return true; };
  workspace.revoke("Checklist access is required.");
  await later(130000);
  assert.deepEqual([app.wiped, server.streams, reads], ["Checklist access is required.", 0, 0]);
});

test("a round that breaks in the page itself loses no change", async t => {
  const {server, app, later, shown, start} = model(t), paths = app.main.paths.bind(app.main);
  await start();
  app.main.paths = () => { app.main.paths = paths; throw new Error("A fault of the page"); };
  server.change("rules");
  await later(500);
  assert.equal(app.isStale, true);
  await later(3000);
  assert.deepEqual([shown().rules, app.isStale], [2, false]);
});

test("a failure beside the view is not said as if the view was old", async t => {
  const {server, app, later, start} = model(t);
  await start();
  app.applyProjects = () => { throw new TemporaryReadFailure(); };
  server.change("projects");
  await later(500);
  assert.deepEqual([app.text, app.isStale], ["The list of projects could not be read again and can be old. Trying again…", true]);
});
