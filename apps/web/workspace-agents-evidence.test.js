/* What a visit knows about the computer of a session, after answers in any order. The lists are real, and each answer is given by hand. */
import assert from "node:assert/strict";
import {after, test} from "node:test";
import {TemporaryReadFailure} from "./read.js";
import {installDom} from "./testing/fake-dom.js";

installDom();
const {Evidence} = await import("./workspace-agents-evidence.js");
const {PagedList, computerKey, sessionKey} = await import("./workspace-agents-reads.js");

const later = new TemporaryReadFailure("later"), tick = () => new Promise(done => setImmediate(done));
const agent = (id, machine, more) => ({id, project_id: "p1", machine_id: machine, lifecycle: "current", activity: "active", ...more});
const on = (machine, ...ids) => ids.map(id => agent(id, machine));
/** A row of the list of all computers: with the names, as the work view has it, or with nothing but the number. */
const names = (machine, ...ids) => ({id: machine, project_id: "p1", session_count: String(ids.length), sessions: on(machine, ...ids)});
const number = (machine, count) => ({id: machine, project_id: "p1", session_count: String(count)});

const lists = [];
after(() => { for (const list of lists) list.abort(); }); // A read without an answer would wait for its deadline.

class Visit {
  evidence = new Evidence();
  parts = new Map();
  #answers = new Map();

  constructor(isQuiet = true) {
    this.isQuiet = isQuiet;
    this.roster = this.#list("roster");
  }

  #list(name) {
    const page = (_build, _cursor, _decoder, _scope, signal) => new Promise((done, fail) => {
      signal.addEventListener("abort", () => fail(signal.reason));
      this.#answers.set(name, given => (given instanceof Error ? fail(given) : done({reset: false, data: {rows: given.rows ?? given, has_more: Boolean(given.next), next_cursor: given.next ?? null}})));
    });
    lists.push(new PagedList({reader: {page}, run: (lane, read) => lane.run(read)}, () => ({build: () => "/x", decoder: "none", scope: {}})));
    return lists.at(-1);
  }

  #key(name) { const [machine, kind] = name.split(":"); return `${computerKey({project_id: machine === "far" ? "p2" : "p1", id: machine})}${kind ? `:${kind}` : ""}`; }

  #find(name) {
    if (name === "roster") return this.roster;
    if (!this.parts.has(this.#key(name))) this.parts.set(this.#key(name), this.#list(name));
    return this.parts.get(this.#key(name));
  }

  /** Begins these reads together and answers them one after another, in `order`. One that is not in there stays under way. */
  async read(given, order = Object.keys(given), how = "read") {
    for (const name of Object.keys(given)) void this.#find(name)[how]().catch(() => {});
    await tick();
    for (const name of order) await this.answer(name, given[name]);
  }

  /** The answer of a read that is under way. */
  async answer(name, given) {
    this.#answers.get(name)(given instanceof Error ? given : structuredClone(given)); // Each reply has rows of its own.
    await tick();
    this.evidence.hear(this.roster, this.parts, this.isQuiet);
  }

  more(given) { return this.read(given, undefined, "more"); }

  fold(name) {
    this.evidence.letGo(this.#key(name), this.#find(name));
    this.parts.delete(this.#key(name));
  }

  /** The lists that the page would read once more now. */
  get again() { return this.evidence.unsettled(this.parts, this.isQuiet).map(key => key.replace(/^machine:\["p1","(\w+)"\]/, "$1")); }

  /** The computer of session one: with "?" when it may not be changed, and with "gone" when no list has the session there any more. */
  get one() {
    const known = this.evidence.about(sessionKey(agent("one")), this.roster, this.parts);
    return known && `${known.agent.machine_id}${known.isCertain ? "" : "?"}${known.isListed ? "" : " gone"}`;
  }
}

/** Mill with one and stay, Ridge with other. `isWork` says that the names stand in the list of all computers. */
async function begun(isWork, isQuiet) {
  const visit = new Visit(isQuiet);
  if (isWork) await visit.read({roster: [names("mill", "one", "stay"), names("ridge", "other")]});
  else for (const parts of [["mill"], ["roster", "mill"], ["mill"]]) {
    if (!visit.roster.isRead) await visit.read({roster: [number("mill", 2), number("ridge", 1)]});
    await visit.read(Object.fromEntries(parts.map(name => [name, name === "mill" ? on("mill", "one", "stay") : [number("mill", 2), number("ridge", 1)]])));
  }
  assert.equal(visit.one, "mill");
  return visit;
}

for (const isWork of [false, true]) {
  const view = isWork ? "the work view" : "the older view", all = {roster: isWork ? [names("mill", "one", "stay"), names("ridge", "other")] : [number("mill", 2), number("ridge", 1)], ...(isWork ? {} : {mill: on("mill", "one", "stay")})};

  test(`a folded list takes neither its failure nor its answer back, in ${view}`, async () => {
    for (const answers of [[later], [later, later, later], [on("mill", "stay")], [on("mill", "stay"), later]]) {
      const visit = await begun(isWork);
      for (const given of answers) await visit.read({"mill:ended": given});
      assert.equal(visit.one, "mill?");
      visit.fold("mill:ended");
      assert.equal(visit.one, "mill?", "folded");
      await visit.read({"mill:ended": later});
      visit.fold("mill:ended");
      assert.equal(visit.one, "mill?", "opened and folded again");
      await visit.read(all);
      assert.equal(visit.one, "mill", "a newer read finds it, and nothing speaks against it");
    }
  });

  test(`a list that still fails is folded: what was read in the meantime does not count, in ${view}`, async () => {
    const visit = await begun(isWork);
    await visit.read({"mill:ended": later});
    await visit.read({...all, "mill:ended": later});
    if (!isWork) await visit.read({mill: all.mill});
    assert.equal(visit.one, "mill?", "it still fails");
    visit.fold("mill:ended");
    assert.equal(visit.one, "mill?");
    await visit.read(all);
    assert.equal(visit.one, "mill");
  });

  test(`a failure anywhere in the project ends it, and only a newer read that finds the session brings it back, in ${view}`, async () => {
    const visit = await begun(isWork);
    await visit.read({ridge: later});
    assert.equal(visit.one, "mill?");
    await visit.read({ridge: on("ridge", "other")});
    assert.equal(visit.one, "mill?", "Ridge can be read again, but nobody looked for the session since");
    await visit.read({roster: later});
    await visit.read(all);
    assert.equal(visit.one, "mill");
    await visit.read({far: later});
    assert.equal(visit.one, "mill", "another project has nothing to do with it");
  });
}

test("after the list of all computers failed, the session has to be found again", async () => {
  const visit = await begun(false), roster = [number("mill", 2), number("ridge", 1)];
  await visit.read({roster: later});
  await visit.read({roster});
  assert.equal(visit.one, "mill?", "the list of Mill is from before");
  await visit.read({mill: on("mill", "one", "stay")});
  assert.equal(visit.one, "mill");
});

test("a further page leaves the rows above it as old as they are", async () => {
  const moved = new Visit();
  await moved.read({roster: {rows: [names("mill", "one", "stay")], next: "c"}, mill: {rows: on("mill", "one", "stay"), next: "c"}});
  await moved.read({ridge: on("ridge", "one", "other")});
  await moved.more({mill: on("mill", "new")});
  assert.equal(moved.one, "ridge?", "the first page of Mill is older than Ridge");
  await moved.more({roster: [names("harbor", "far")]});
  assert.equal(moved.one, "ridge?", "and so is the row of Mill");
  const left = new Visit();
  await left.read({mill: {rows: on("mill", "one", "stay"), next: "c"}});
  await left.read({ridge: on("ridge", "one", "other")});
  await left.more({mill: on("mill", "new")});
  await left.read({mill: on("mill", "stay", "new")});
  assert.equal(left.one, "ridge", "the old rows of Mill said nothing new with the further page");
  const came = new Visit();
  await came.read({roster: {rows: [names("mill", "stay")], next: "c"}});
  await came.read({mill: on("mill", "one", "stay")});
  await came.more({roster: [names("ridge", "other")]});
  assert.equal(came.one, "mill", "it came after the row of Mill was read, and nobody read that again");
});

test("a complete row of a computer without the session counts as soon as it is there", async () => {
  const visit = await begun(true), gone = {roster: {rows: [names("mill", "stay")], next: "c"}};
  await visit.read({"mill:ended": on("mill", "one", "stay")});
  await visit.read({...gone, "mill:ended": on("mill", "stay")}, ["roster"]);
  assert.equal(visit.one, "mill?", "the list of Mill is still under way");
  await visit.read({"mill:ended": on("mill", "stay")});
  assert.equal(visit.one, "mill? gone");
  await visit.more({roster: [names("ridge", "one", "other")]});
  assert.equal(visit.one, "ridge", "a further page is newer than the rows above it");
});

test("two answers of one moment that disagree prove nothing, whichever comes first", async () => {
  for (const order of [["roster", "mill:ended"], ["mill:ended", "roster"]]) {
    const visit = await begun(true), had = on("mill", "one", "stay");
    await visit.read({roster: [names("mill", "stay"), names("ridge", "other")], "mill:ended": had}, order);
    assert.equal(visit.one, "mill?", order.join());
    await visit.read({roster: [names("mill", "one", "stay"), names("ridge", "other")], "mill:ended": had}, order);
    assert.equal(visit.one, "mill");
  }
});

test("a list speaks only of those that it would have", async () => {
  const part = await begun(true);
  await part.read({mill: on("mill", "one", "stay")});
  const cut = {roster: [{...names("mill", "stay"), session_count: "2"}, names("ridge", "other")], mill: on("mill", "one", "stay")};
  for (let turn = 0; turn < 2; turn += 1) {
    await part.read(cut);
    assert.equal(part.one, "mill", "two sessions, and the row names one of them");
  }
  await part.read({"mill:ended": {rows: on("mill", "stay"), next: "c"}});
  assert.equal(part.one, "mill", "the list goes on");
  for (const [activity, wanted] of [["quiet", "mill"], ["active", "mill?"]]) {
    const visit = new Visit(false);
    await visit.read({roster: [names("mill", "stay")], mill: [agent("one", "mill", {activity}), agent("stay", "mill")]});
    await visit.read({roster: [names("mill", "stay")]});
    assert.equal(visit.one, wanted, `${activity}, while quiet ones are left out`);
  }
  const ended = await begun(false);
  await ended.read({"mill:ended": [agent("one", "mill", {lifecycle: "ended"}), agent("stay", "mill")]});
  await ended.read({mill: on("mill", "stay")});
  assert.equal(ended.one, "mill", "it ended there, so the list of the others lacks it");
});

test("a computer that is not in the whole list any more has nobody", async () => {
  const visit = await begun(false);
  await visit.read({roster: {rows: [number("ridge", 1)], next: "c"}});
  assert.equal(visit.one, "mill", "it can stand on the next page");
  await visit.read({roster: [number("ridge", 1)]});
  assert.equal(visit.one, "mill?");
});

test("without names a new number is a doubt until the list of that computer comes", async () => {
  const visit = await begun(false), given = {roster: [number("mill", 3), number("ridge", 1)], mill: [...on("mill", "one", "stay"), agent("new", "mill", {activity: "quiet"})]};
  await visit.read(given, ["roster"]);
  assert.equal(visit.one, "mill?");
  await visit.read({mill: given.mill});
  assert.equal(visit.one, "mill");
  await visit.read({roster: given.roster});
  assert.equal(visit.one, "mill", "the same number says nothing new");
  visit.isQuiet = false;
  await visit.read({roster: [number("mill", 2), number("ridge", 1)]});
  assert.equal(visit.one, "mill", "without the quiet ones the number is another one, and not a new one");
});

/** The two rows of the older view, with this many sessions on Mill. */
const counted = count => [number("mill", count), number("ridge", 1)];

test("a number that does not fit the list is a doubt, whichever of them came last, until the list is read again", async () => {
  for (const order of [["mill", "roster"], ["roster", "mill"]]) {
    const visit = await begun(false);
    await visit.read({roster: counted(1), mill: on("mill", "one", "stay")}, order);
    assert.deepEqual([visit.one, visit.again], ["mill?", ["mill"]], order.join());
    await visit.read({roster: counted(1)});
    assert.equal(visit.one, "mill?", "the same number again settles nothing");
    await visit.read({roster: counted(2)});
    assert.equal(visit.one, "mill?", "and neither does one that fits the old list by chance");
    await visit.read({mill: on("mill", "one", "stay")});
    assert.deepEqual([visit.one, visit.again], ["mill", []]);
  }
});

test("a list is read again only when all answers are there and none failed", async () => {
  const visit = await begun(false), stale = {roster: counted(1), mill: on("mill", "one", "stay"), "mill:ended": on("mill", "one", "stay")};
  await visit.read(stale, ["roster"]);
  assert.deepEqual([visit.one, visit.again], ["mill?", []], "the lists are under way");
  await visit.read({"mill:ended": stale["mill:ended"], mill: later});
  assert.deepEqual([visit.one, visit.again], ["mill?", []], "a list that failed has its own Retry");
  const opened = await begun(false);
  await opened.read({"mill:ended": []}, []);
  await opened.read({roster: counted(1), mill: stale.mill});
  assert.deepEqual([opened.one, opened.again], ["mill?", []], "one of the lists is read for the first time");
  const both = await begun(false);
  await both.read(stale);
  assert.deepEqual(both.again, ["mill", "mill:ended"]);
  both.fold("mill:ended");
  await both.read({roster: counted(2), mill: on("mill", "one", "stay")});
  assert.equal(both.one, "mill", "a newer read of both");
  const folded = await begun(false);
  await folded.read({roster: counted(2), "mill:ended": on("mill", "one", "stay", "new"), mill: []}, ["roster", "mill:ended"]);
  folded.fold("mill:ended");
  await folded.answer("mill", on("mill", "one", "stay"));
  assert.equal(folded.one, "mill?", "a list that did not fit is folded, and the other one is not newer than it");
  await folded.read({mill: on("mill", "one", "stay")});
  assert.equal(folded.one, "mill");
});

test("where the row has all names, its number says nothing more", async () => {
  const visit = await begun(true);
  await visit.read({"mill:ended": on("mill", "one", "stay", "new"), roster: [names("mill", "one", "stay"), names("ridge", "other")]});
  assert.deepEqual([visit.one, visit.again], ["mill", []], "only the new one is in doubt");
});

test("what the number says without quiet ones is no measure for the one with them", async () => {
  const visit = new Visit(false), mine = on("mill", "one", "stay");
  await visit.read({roster: counted(2)});
  await visit.read({mill: mine});
  await visit.read({roster: counted(2), mill: mine});
  assert.equal(visit.one, "mill");
  visit.isQuiet = true;
  await visit.read({mill: mine, roster: counted(2)});
  assert.deepEqual([visit.one, visit.again], ["mill?", ["mill"]], "one can have left, with an ended one in the number");
});

test("with quiet ones the server of today counts ended ones too, and how many is learned from a list that is newer than the number", async () => {
  const visit = new Visit(), mine = on("mill", "one", "stay");
  await visit.read({roster: counted(5)});
  await visit.read({mill: mine});
  assert.equal(visit.one, "mill");
  await visit.read({roster: counted(5), mill: mine});
  assert.deepEqual([visit.one, visit.again], ["mill?", ["mill"]], "three more, and nobody knows yet who they are");
  await visit.read({mill: mine});
  for (const order of [["roster", "mill"], ["mill", "roster"]]) {
    await visit.read({roster: counted(5), mill: mine}, order);
    assert.deepEqual([visit.one, visit.again], ["mill", []], "three ended ones");
  }
  await visit.read({roster: counted(4), mill: mine});
  assert.equal(visit.one, "mill?", "one of them left, or one of the two");
  const strict = new Visit(false);
  await strict.read({roster: counted(5)});
  for (const given of [{mill: mine}, {roster: counted(5), mill: mine}, {mill: mine}]) await strict.read(given);
  await strict.read({roster: counted(5), mill: mine});
  assert.equal(strict.one, "mill?", "without quiet ones there are no ended ones in the number");
});

test("a list that goes on fits as long as the number stays the same", async () => {
  const visit = new Visit(), start = {rows: on("mill", "one", "stay"), next: "c"};
  await visit.read({roster: counted(60)});
  await visit.read({mill: start});
  await visit.read({roster: counted(60), mill: start});
  assert.deepEqual([visit.one, visit.again], ["mill", []]);
  await visit.read({roster: counted(59), mill: start});
  assert.deepEqual([visit.one, visit.again], ["mill?", ["mill"]]);
  await visit.read({mill: start});
  assert.equal(visit.one, "mill");
});

test("a row without quiet ones does not take the place of a full one", async () => {
  const visit = new Visit(), quiet = agent("one", "mill", {activity: "quiet"});
  await visit.read({roster: [{...names("mill", "stay"), sessions: [quiet, ...on("mill", "stay")], session_count: "2"}], mill: [quiet, ...on("mill", "stay")]});
  assert.equal(visit.one, "mill");
  await visit.read({roster: [names("mill", "stay")]});
  assert.equal(visit.one, "mill?");
  visit.isQuiet = false;
  await visit.read({roster: [names("mill", "stay")]});
  assert.equal(visit.one, "mill?");
  await visit.read({mill: [quiet, ...on("mill", "stay")]});
  assert.equal(visit.one, "mill");
});

test("two reads of one moment that have it on two computers prove neither, also after one of them is read again", async () => {
  for (const order of [["mill", "ridge"], ["ridge", "mill"]]) {
    const visit = await begun(false), both = {mill: on("mill", "one", "stay"), ridge: on("ridge", "one", "other")};
    await visit.read(both, order);
    assert.equal(visit.one, "ridge?", order.join());
    await visit.read({mill: on("mill", "stay")});
    assert.equal(visit.one, "ridge?", "it was on both, so it can have left Ridge as well");
    await visit.read({ridge: both.ridge});
    assert.equal(visit.one, "ridge");
  }
});

test("a session that moved is certain on its new computer, and never comes back from an older row", async () => {
  const visit = await begun(false);
  await visit.read({mill: later, ridge: later});
  await visit.read({ridge: on("ridge", "one", "other")});
  for (let turn = 0; turn < 3; turn += 1) {
    assert.equal(visit.one, "ridge?", "the old row of Mill still says something else");
    await visit.read({mill: later});
  }
  await visit.read({mill: on("mill", "stay")});
  assert.equal(visit.one, "ridge");
  const folded = await begun(false);
  await folded.read({ridge: on("ridge", "one", "other")});
  folded.fold("mill");
  assert.equal(folded.one, "ridge?", "the row that disagreed is folded away");
  await folded.read({ridge: on("ridge", "one", "other")});
  assert.equal(folded.one, "ridge");
  const lost = await begun(false);
  await lost.read({ridge: on("ridge", "one", "other")});
  await lost.read({ridge: on("ridge", "other")});
  assert.equal(lost.one, "ridge? gone", "the last place that is known, and not the older one");
});

test("a project that the reader may not see any more is forgotten", async () => {
  const visit = await begun(true);
  visit.evidence.keep(project => project !== "p1");
  assert.equal(visit.one, null);
});
