/* Answers in any order, in a real browser. The server decides an answer at one moment and it arrives at another, so what comes last is not always what is true. The buttons
 * that change the computer of a session may never name a computer that an answer on the page has ruled out. */
import assert from "node:assert/strict";
import {test} from "node:test";
import * as given from "./workspace-agents-bench.test.js";

const {agent, computer, skip} = given, machines = ["mill", "ridge", "harbor"], one = 'session:["alpha","one"]', mill = 'machine:["alpha","mill"]';
const nap = ms => new Promise(done => setTimeout(done, ms));
let bench, state, tab;
given.useBench(ready => { ({bench, state, tab} = ready); });

const failing = wanted => { state.refuse = path => (path.includes(wanted) ? 503 : null); };
/** Presses all buttons that stand there and those that stood there before, and gives the computers that they ask for. The books of a random round look at the same moment. */
const targets = () => tab.run(() => {
  if (!document.querySelector(".proofs")) document.querySelector("[data-key='session:details']")?.click();
  const now = [...document.querySelectorAll(".computer-changes button")];
  window.kept ??= new Set();
  for (const node of now) window.kept.add(node);
  for (const node of window.kept) node.click();
  const asked = [...new Set(window.asked.splice(0).filter(([name]) => name === "computer").map(([, , {machine}]) => machine))];
  const wrong = window.mayChange && asked.map(machine => [machine, window.mayChange(machine)]).find(([, why]) => why);
  return {shown: now.length, asked, ...(wrong && {wrong})};
});
const none = {shown: 0, asked: []}, only = machine => ({shown: 3, asked: [machine]});

/** Session one on Mill with its details open, beside `stay`, and other on Ridge. */
async function opened({hasWork = false, stay = [agent("stay")], isQuiet = true, session = agent("one"), more = {}, first = mill} = {}) {
  const all = [session, ...stay, agent("other", {machine_id: "ridge"})];
  const place = () => { state.computers = ["mill", "ridge"].map(id => computer(id, id, all.filter(row => row.machine_id === id && row.lifecycle === "current"))); };
  await bench.open("agents", {sessions: all, ...more}, {hasWork});
  place();
  if (isQuiet) await bench.press("scope:quiet");
  await bench.live();
  for (const key of [first, one, "session:details"].filter(Boolean)) await bench.press(key);
  await tab.until("the notes", () => window.page.panel.notes.isRead);
  return {session, stay, all, place, move: () => { session.machine_id = "ridge"; place(); }};
}
/** A live change whose reads wait: `end` is what comes of it. */
async function heldChange(count = 3) {
  state.held = [];
  const end = bench.live();
  await bench.holds(count);
  return {end};
}
/** One answer arrives. The list can be under way again right after it, so its number tells. */
async function arrives(part, key = null) {
  const number = await tab.run(wanted => (wanted ? window.page.parts.get(wanted) : window.page.list).number, key);
  bench.release(part);
  await tab.until(`the answer of ${part}`, (wanted, old) => (wanted ? window.page.parts.get(wanted) : window.page.list).number !== old, key, number);
}
const finished = async ({end}) => { bench.release("", true); return end; };

for (const isLate of [false, true]) {
  test(`a number that comes last and does not fit the list is a doubt, when the list was ${isLate ? "decided before and comes after it" : "there before"}`, {skip}, async () => {
    const {move} = await opened();
    assert.deepEqual(await targets(), only("mill"));
    const change = await heldChange(), from = state.reads.length;
    bench.decide("machine_id=mill");
    if (!isLate) await arrives("machine_id=mill", mill);
    move();
    await arrives("roster");
    assert.deepEqual(await targets(), none, "one session on Mill, and the list names two");
    if (isLate) await arrives("machine_id=mill", mill);
    assert.deepEqual(await targets(), none, "still under way");
    bench.release("received");
    assert.equal(await Promise.race([change.end, nap(150).then(() => "waits")]), "waits", "the second read belongs to this live change");
    assert.equal(await finished(change), "current");
    assert.deepEqual(await targets(), none);
    assert.deepEqual(state.reads.slice(from).map(path => /machine_id=\w+/.exec(path)?.[0]), ["machine_id=mill"], "the list was read once more by itself, and nothing else");
    assert.equal(await tab.run(() => window.page.panel.isListed), false);
  });
}

test("a session that stayed gets its buttons back by itself after a number that came last", {skip}, async () => {
  const {stay, place} = await opened(), change = await heldChange();
  await arrives("machine_id=mill", mill);
  stay[0].machine_id = "ridge";
  place();
  await arrives("roster");
  assert.deepEqual(await targets(), none, "somebody left");
  assert.equal(await finished(change), "current");
  assert.deepEqual(await targets(), only("mill"));
  const next = await heldChange();
  await arrives("machine_id=mill", mill);
  stay[0].machine_id = "mill";
  place();
  failing("machine_id=mill");
  assert.equal(await finished(next), "TemporaryReadFailure", "the read that should settle it failed, so the live updates try again");
  assert.deepEqual(await targets(), none);
  failing("nothing");
  assert.equal(await bench.live(), "current");
  assert.deepEqual(await targets(), only("mill"));
});

test("hiding quiet agents does not take back that a full row lacked a quiet one", {skip}, async () => {
  const stay = Array.from({length: 50}, (_, at) => agent(`stay${at}`)), session = agent("one", {activity: "quiet"});
  const {move} = await opened({hasWork: true, stay, session, first: null, more: {pageRows: 1}}); // Ridge stands on the next page.
  await tab.run(key => window.page.readPart(key), mill);
  assert.deepEqual(await targets(), only("mill"));
  const change = await heldChange();
  move();
  await arrives("roster");
  assert.deepEqual(await targets(), none, "Mill names fifty, and not this one");
  const waiting = state.held.length;
  await bench.press("scope:quiet");
  await bench.holds(waiting + 3);
  await arrives("roster");
  assert.deepEqual(await targets(), none, "a row without quiet agents says nothing about this one");
  await finished(change);
  assert.deepEqual(await targets(), none);
});

test("the server of today counts ended sessions with the quiet ones, and that is learned once", {skip}, async () => {
  const gone = agent("gone", {lifecycle: "ended"}), {move} = await opened({stay: [agent("stay"), gone], more: {countsEnded: true}});
  assert.deepEqual(await targets(), only("mill"), "the list is newer than the number");
  const listReads = () => state.reads.filter(path => path.includes("machine_id=mill")).length;
  for (const wanted of [2, 1, 1]) {
    const before = listReads();
    assert.equal(await bench.live(), "current");
    assert.deepEqual([await targets(), listReads() - before], [only("mill"), wanted]);
  }
  const change = await heldChange();
  await arrives("machine_id=mill", mill);
  move();
  await arrives("roster");
  assert.deepEqual(await targets(), none);
  assert.equal(await finished(change), "current");
  assert.deepEqual(await targets(), none);
});

/**
 * Runs in the page. `mayChange(machine)` tells why its buttons may not be there, from two books that know nothing of the page's own rule. One goes by arrival: since the last
 * answer that had the session on that computer another one failed, lacked it or had it elsewhere, or a list like that was folded. The other goes by the truth: each row says
 * at which move the server decided it, and an answer of a later move than the best one for that computer lacked the session, had it elsewhere or gave another number.
 */
function keepBooks() {
  const {page} = window, settle = page.settle.bind(page), last = new Map(), good = new Map(), bad = new Map(), best = new Map(), against = new Map(), sizes = new Map();
  const isIt = row => row.id === "one", machines = ["mill", "ridge", "harbor"], ownOf = key => JSON.parse(key.slice(key.indexOf("["), key.indexOf("]") + 1))[1];
  const raise = (book, machine, truth, why) => { if (truth > (book.get(machine)?.truth ?? -1)) book.set(machine, {truth, why}); };
  let at = 0, lists = new Map(), isQuietOne = false;
  const doubt = (why, truth, which = () => true) => { for (const machine of machines.filter(which)) { bad.set(machine, {at: at += 1, why}); if (truth !== null) raise(against, machine, truth, why); } };
  const found = (rows, isWhole, own, name, truth) => {
    const row = rows.find(isIt);
    if (row) { isQuietOne = row.activity === "quiet"; good.set(row.machine_id, at += 1); raise(best, row.machine_id, truth); }
    if (row) doubt(`${name} has it on ${row.machine_id}`, truth, machine => machine !== row.machine_id);
    else if (isWhole) doubt(`${name} lacks it`, truth, machine => machine === own);
  };
  const fits = own => {
    const list = sizes.get(own), row = page.list.rows.find(({id}) => id === own), scope = Number(page.scope.isQuiet);
    if (list && row?.past && !row.sessions && row.truth > list && row.past[row.truth][scope] !== row.past[list][scope]) raise(against, own, row.truth, "the number is another one");
  };
  const readRoster = ({rows, next}, old = []) => {
    const isCovered = page.scope.isQuiet || !isQuietOne;
    for (const row of rows.filter(one => !old.includes(one))) {
      if (row.sessions) found(row.sessions, isCovered && Number(row.session_count) === row.sessions.length, row.id, `the row of ${row.id}`, row.truth);
      fits(row.id);
    }
    if (!next && isCovered) doubt("the whole list lacks the computer", rows[0]?.truth ?? null, machine => !rows.some(({id}) => id === machine));
  };
  const readList = (key, list) => {
    const old = last.get(list) ?? {}, isNew = list.isRead && list.rows !== old.rows;
    if (list.error && !old.error) doubt(`${key} failed`, null);
    if (isNew && key === "roster") readRoster(list, old.rows);
    else if (isNew) {
      const truth = list.rows[0]?.truth ?? null;
      found(list.rows, !list.next, ownOf(key), key, truth);
      if (truth !== null) { sizes.set(ownOf(key), truth); fits(ownOf(key)); }
    }
    last.set(list, {rows: list.rows, error: list.error});
  };
  const folded = (key, list) => {
    if (page.parts.get(key) === list || !page.list.rows.some(row => row.id === ownOf(key))) return;
    if (list.error) doubt(`${key} was folded while it failed`, null);
    doubt(`${key} was folded and had it elsewhere`, null, machine => list.rows.some(row => isIt(row) && row.machine_id !== machine));
  };
  page.settle = () => {
    readList("roster", page.list);
    for (const [key, list] of page.parts) readList(key, list);
    settle();
    for (const [key, list] of lists) folded(key, list);
    lists = new Map(page.parts);
  };
  window.mayChange = machine => {
    const parts = [...page.parts.values()], rows = [...page.list.rows.flatMap(row => row.sessions ?? []), ...parts.flatMap(list => list.rows)], late = against.get(machine);
    if ([page.list, ...parts].some(list => list.error)) return "a list fails";
    if (rows.some(row => isIt(row) && row.machine_id !== machine)) return "a row has it elsewhere";
    if (late && late.truth > (best.get(machine)?.truth ?? -1)) return `${late.why}, and that is newer`;
    return (good.get(machine) ?? 0) > (bad.get(machine)?.at ?? 0) ? null : bad.get(machine)?.why ?? "nothing had it there";
  };
}

/** A round of its own for each number, always the same one. */
const dice = seed => () => {
  let t = (seed += 0x6D2B79F5);
  t = Math.imul(t ^ (t >>> 15), t | 1);
  t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const [rounds, first] = [process.env.AGENTS_ROUNDS ?? 12, process.env.AGENTS_FIRST_ROUND ?? 1].map(Number);

/** The server of a round. Each row says at which move it was decided, and each computer what its number was at every move. */
function randomServer(roll) {
  const session = agent("one", {activity: roll() < 0.3 ? "quiet" : "active"}), others = machines.flatMap(id => [0, 1].map(at => agent(`${id}-${at}`, {machine_id: id, lifecycle: roll() < 0.2 ? "ended" : "current"})));
  const all = [session, ...others], past = Object.fromEntries(machines.map(id => [id, []])), pick = list => list[Math.floor(roll() * list.length)];
  let truth = -1;
  const place = () => {
    truth += 1;
    for (const row of all) row.truth = truth;
    state.computers = machines.map(id => {
      const here = all.filter(row => row.machine_id === id && row.lifecycle === "current"), ended = all.filter(row => row.machine_id === id && row.lifecycle !== "current").length;
      past[id].push([here.filter(row => row.activity !== "quiet").length, here.length + (state.countsEnded ? ended : 0)]);
      return computer(id, id, here, {truth, past: past[id].slice()});
    });
    state.sessions = all.map(row => ({...row}));
  };
  const moveOne = row => { row.machine_id = pick(machines.filter(id => id !== row.machine_id)); place(); };
  return {session, place, goHome: () => { session.machine_id = "mill"; place(); }, move: () => moveOne(session), shuffle: () => moveOne(pick(others)), wake: () => { session.activity = session.activity === "quiet" ? "active" : "quiet"; place(); }};
}

async function randomRound(seed) {
  const roll = dice(seed), pick = list => list[Math.floor(roll() * list.length)], hasWork = roll() < 0.4, log = [`round ${seed}`, hasWork ? "work" : "older"], server = randomServer(roll);
  const click = words => tab.run(wanted => { [...document.querySelectorAll("#main button")].find(node => node.checkVisibility() && new RegExp(wanted).test(node.dataset.key ?? ""))?.click(); }, words);
  await bench.open("agents", {countsEnded: roll() < 0.5, pageRows: roll() < 0.3 ? 2 : 50}, {hasWork});
  server.place();
  await tab.run(keepBooks);
  await bench.press("scope:quiet");
  await tab.until("Mill", key => document.querySelector(`[data-key='${key}']`), mill);
  if (!hasWork) await bench.press(mill);
  await bench.press(one);
  state.held = [];
  const acts = {
    move: server.move, shuffle: server.shuffle, wake: server.wake, mend: () => failing("nothing"), quiet: () => click("^scope:quiet$"), more: () => click("^roster:more$"),
    live: () => tab.run(() => { void window.live(); }),
    fail: () => failing(pick(["machine_id=mill", "machine_id=ridge", "include_ended", "/v1/agents?", "roster"])),
    ended: () => click(`^machine:.*${pick(machines)}"\\]:ended$`), fold: () => click(`^machine:.*${pick(machines)}"\\]$`), retry: () => click(`^machine:.*${pick(machines)}.*:retry$`),
    again: async () => { if (roll() < 0.5) await tab.run(() => window.page.close()); await click('^session:.*"one"'); },
    decide: () => { for (const read of state.held) if (roll() < 0.5) read.decide(); },
    answer: async () => { state.held.splice(Math.floor(roll() * state.held.length), 1)[0]?.(); await nap(3); },
    all: async () => { state.held.splice(0).forEach(answer => answer()); await nap(5); },
    // A live change whose answers are decided around a move, and that arrive in any order. Before it everything is read, mostly with the session on Mill.
    cross: async () => {
      failing("nothing");
      if (roll() < 0.8) server.goHome();
      await acts.all();
      state.held = null;
      await bench.live();
      if (!await tab.run(() => window.page.panel.key)) await click('^session:.*"one"');
      await targets();
      state.held = [];
      await acts.live();
      await nap(6);
      acts.decide();
      (roll() < 0.6 ? server.move : server.shuffle)();
      if (roll() < 0.3) await acts.quiet();
      for (let left = state.held.length; left > 0; left -= 1) await acts.answer();
    },
  };
  const names = [...Object.keys(acts), "ended", "fold", "live", "live", "move", "decide", "all", "all", "all", "answer", "answer", "answer", "cross", "cross", "cross", "mend"];
  const looked = async () => {
    const {wrong = null} = await targets();
    assert.equal(wrong, null, `${log.join(" ")}: ${wrong?.join(", though ")}`);
  };
  for (let step = 0; step < 24; step += 1) {
    log.push(pick(names));
    await acts[log.at(-1)]();
    await looked();
  }
  failing("nothing");
  if (roll() < 0.6) server.goHome();
  await acts.all();
  state.held = null;
  assert.equal(await bench.live(), "current", log.join(" "));
  if (!await tab.run(() => window.page.panel.key)) await click('^session:.*"one"');
  await looked();
  const isListed = await tab.run(() => Boolean(window.page.panel.agent && window.page.panel.isListed));
  assert.deepEqual(await targets(), isListed ? only(server.session.machine_id) : none, `${log.join(" ")}: all is read`);
  assert.deepEqual(tab.problems, []);
  return isListed;
}

test("no order of moves, folds, failures and late answers gives a button for a computer that an answer ruled out", {skip}, async t => {
  let listed = 0;
  for (let seed = first; seed < first + rounds; seed += 1) listed += Number(await randomRound(seed));
  if (rounds > 8) assert.ok(listed > rounds / 4, `${listed} of ${rounds} rounds end with buttons`);
  t.diagnostic(`${rounds} rounds, ${listed} of them end with buttons`);
});
