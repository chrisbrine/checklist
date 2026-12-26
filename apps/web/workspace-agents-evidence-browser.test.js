/* The buttons that change the computer of a session, in a real browser: they may name a computer only while everything that was read agrees on it. */
import assert from "node:assert/strict";
import {test} from "node:test";
import {agent, computer, skip, useBench} from "./workspace-agents-bench.test.js";

let bench, tab, state;
useBench(given => { ({bench, tab, state} = given); });

const one = 'session:["alpha","one"]', mill = 'machine:["alpha","mill"]', ridge = 'machine:["alpha","ridge"]', changes = ["Give full access…", "Rename computer…", "Revoke computer…"];
/** The computer under Details, the head, the buttons that change a computer, and whether the page says that the session left the list. */
const details = () => tab.run(() => ({computer: document.querySelector(".proofs dd").textContent, head: document.getElementById("detail-heading").textContent,
  targets: [...document.querySelectorAll(".computer-changes button")].map(node => JSON.parse(node.dataset.key.slice(node.dataset.key.indexOf("[")))[1]), isGone: document.getElementById("detail-body").innerText.includes("not in the list any more")}));

/** Session one moves from Mill to Ridge while the lists of both computers fail, on a server without the work view. */
async function movedWhileListsFail() {
  const session = agent("one"), stay = agent("stay"), other = agent("other", {machine_id: "ridge"});
  await bench.open("agents", {computers: [computer("mill", "Mill", [session, stay]), computer("ridge", "Ridge", [other])], sessions: [session, stay, other]}, {hasWork: false});
  for (const key of [mill, ridge]) await bench.press(key);
  await tab.until("both lists", () => document.querySelectorAll(".agent-row").length === 3);
  await bench.press(one);
  await bench.press("session:details");
  await tab.run(() => { window.firstButtons = [...document.querySelectorAll(".computer-changes button")]; });
  state.refuse = path => (path.startsWith("/v1/agents?") ? 503 : null);
  Object.assign(session, {machine_id: "ridge", label: "Moved one"});
  state.computers = [computer("mill", "Mill", [stay]), computer("ridge", "Ridge", [session, other])];
  assert.equal(await bench.live(), "TemporaryReadFailure");
  state.refuse = () => null;
  return {session, stay, other};
}
const retried = async (key, left) => {
  await bench.press(`${key}:retry`);
  await tab.until("the list", count => document.querySelectorAll("#list .trouble").length === count && !document.querySelector("#list").innerText.includes("Retrying"), left);
};

test("a session that moved is followed when the list of its old computer is tried again first", {skip}, async () => {
  await movedWhileListsFail();
  await retried(mill, 1);
  assert.deepEqual(await details(), {computer: "Mill", head: "Session one", targets: [], isGone: true}, "no list has it now, so no computer can be changed");
  await retried(ridge, 0);
  assert.deepEqual(await details(), {computer: "Ridge", head: "Moved one", targets: ["ridge", "ridge", "ridge"], isGone: false});
  for (const words of changes) await bench.pressWords(words, "#detail");
  assert.deepEqual(await bench.asked(), ["grant", "rename", "revoke"].map(kind => ["computer", kind, {project: "alpha", machine: "ridge"}]));
});

test("a session that moved is followed when the list of its new computer is tried again first", {skip}, async () => {
  await movedWhileListsFail();
  await retried(ridge, 1);
  assert.deepEqual(await details(), {computer: "Ridge", head: "Moved one", targets: [], isGone: false}, "the old list still has it on Mill, so nobody can be sure");
  await retried(mill, 0);
  assert.deepEqual((await details()).targets, ["ridge", "ridge", "ridge"]);
});

const failing = wanted => { state.refuse = path => (path.includes(wanted) ? 503 : null); };
/** What the buttons that stand there now, and then those that stood there before the move, ask for. */
const pressedAll = () => tab.run(() => {
  const nodes = [...document.querySelectorAll(".computer-changes button")];
  for (const node of [...nodes, ...window.firstButtons]) node.click();
  return window.asked.splice(0).map(([, kind, target]) => `${kind} ${target.machine}`);
});

test("the list of the old computer fails again and again: no computer can be changed until both lists are read", {skip}, async () => {
  await movedWhileListsFail();
  assert.deepEqual([(await details()).targets, await pressedAll()], [[], []], "both lists failed");
  failing("/v1/agents?");
  for (const key of [mill, mill, ridge]) await retried(key, 2);
  assert.deepEqual([(await details()).targets, await pressedAll()], [[], []], "every Retry failed too");
  failing("nothing");
  await retried(mill, 1);
  await retried(ridge, 0);
  assert.deepEqual([await details(), await pressedAll()], [{computer: "Ridge", head: "Moved one", targets: ["ridge", "ridge", "ridge"], isGone: false}, ["grant ridge", "rename ridge", "revoke ridge"]]);
});

for (const isEnded of [true, false]) {
  test(`the old computer never comes back from a failed list after the session ${isEnded ? "ended" : "moved on"}`, {skip}, async () => {
    const {session, stay, other} = await movedWhileListsFail(), last = {computer: "Ridge", head: "Moved one", targets: [], isGone: true};
    failing("machine_id=mill");
    await retried(ridge, 1);
    assert.deepEqual([await details(), await pressedAll()], [{...last, isGone: false}, []]);
    Object.assign(session, isEnded ? {lifecycle: "ended"} : {machine_id: "harbor", label: "On Harbor"});
    state.computers = [computer("mill", "Mill", [stay]), computer("ridge", "Ridge", [other]), ...(isEnded ? [] : [computer("harbor", "Harbor", [session])])];
    assert.equal(await bench.live(), "TemporaryReadFailure");
    assert.deepEqual([await details(), await pressedAll()], [last, []], "Ridge lost it, and the old row of Mill proves nothing");
    await retried(mill, 1);
    assert.deepEqual([await details(), await pressedAll()], [last, []], "another failed Retry");
    await bench.press(one);
    assert.deepEqual(await bench.text("#detail-heading"), ["Moved one"], "the old row, pressed again, does not bring the old computer back either");
    await bench.press("session:details");
    if (!isEnded) {
      await bench.press('machine:["alpha","harbor"]');
      await tab.until("Harbor", () => document.getElementById("detail-heading").textContent === "On Harbor");
      assert.deepEqual([(await details()).targets, await pressedAll()], [[], []], "Mill still says something else");
    }
    failing("nothing");
    await retried(mill, 0);
    assert.deepEqual([await details(), await pressedAll()], isEnded ? [last, []]
      : [{computer: "Harbor", head: "On Harbor", targets: ["harbor", "harbor", "harbor"], isGone: false}, ["grant harbor", "rename harbor", "revoke harbor"]]);
    assert.deepEqual(tab.problems, []);
  });
}

test("with the work view too, a computer can be changed only while the last read of each of its lists went well", {skip}, async () => {
  const session = agent("one"), given = [computer("mill", "Mill", [session]), computer("ridge", "Ridge", [agent("other", {machine_id: "ridge"})])];
  await bench.open("agents", {computers: given, sessions: [session, agent("gone", {lifecycle: "ended"})]});
  for (const key of ["scope:quiet", one, "session:details", `${mill}:ended`]) await bench.press(key);
  await tab.until("the ended one", () => document.querySelectorAll(".agent-row").length === 3);
  assert.deepEqual((await details()).targets, ["mill", "mill", "mill"]);
  for (const part of ["/roster", "machine_id=mill"]) {
    failing(part);
    assert.equal(await bench.live(), "TemporaryReadFailure");
    assert.deepEqual([(await details()).targets, (await bench.text(".agent-row")).length], [[], 3], `${part}: the rows stay to read`);
    failing("nothing");
    assert.equal(await bench.live(), "current");
    assert.deepEqual((await details()).targets, ["mill", "mill", "mill"]);
  }
});

test("a newer list without the session takes the buttons, though an older one still has it", {skip}, async () => {
  const session = agent("one"), stay = agent("stay");
  await bench.open("agents", {computers: [computer("mill", "Mill", [session, stay])], sessions: [session, stay]}, {hasWork: false});
  for (const key of ["scope:quiet", mill, one, "session:details", `${mill}:ended`]) await bench.press(key);
  await tab.until("both lists", () => window.page.parts.size === 2 && [...window.page.parts.values()].every(part => part.isRead));
  assert.deepEqual((await details()).targets, ["mill", "mill", "mill"]);
  Object.assign(session, {machine_id: "ridge"});
  await tab.run(key => window.page.readPart(key), mill);
  assert.deepEqual((await details()).targets, [], "the list with the ended ones is older");
  assert.equal(await bench.live(), "current");
  assert.deepEqual([(await details()).targets, (await details()).isGone], [[], true]);
});

test("an open session stays in the list while the newest list that had it is closed", {skip}, async () => {
  const session = agent("one");
  await bench.open("agents", {computers: [computer("mill", "Mill", [session])], sessions: [session]}, {hasWork: false});
  for (const key of ["scope:quiet", mill, one, "session:details", `${mill}:ended`]) await bench.press(key);
  await tab.until("both lists", () => window.page.parts.size === 2 && [...window.page.parts.values()].every(part => part.isRead));
  state.held = [];
  await bench.press("scope:quiet");
  await bench.holds(3);
  bench.release("roster");
  await tab.until("the computers", () => !window.page.list.isLoading);
  assert.deepEqual(await details(), {computer: "Mill", head: "Session one", targets: ["mill", "mill", "mill"], isGone: false}, "the list of Mill is older, and it says the same");
  bench.release("", true);
});

test("a folded computer still tells where its open session is, and its lists open again", {skip}, async () => {
  const session = agent("one");
  await bench.open("agents", {computers: [computer("mill", "Mill", [session])], sessions: [session, agent("gone", {lifecycle: "ended"})]}, {hasWork: false});
  for (const key of ["scope:quiet", mill, one, "session:details", `${mill}:ended`]) await bench.press(key);
  await tab.until("the ended one", () => document.querySelectorAll(".agent-row").length === 2);
  await bench.press(mill);
  assert.equal(await bench.live(), "current");
  assert.deepEqual(await details(), {computer: "Mill", head: "Session one", targets: ["mill", "mill", "mill"], isGone: false});
  await tab.run(() => window.page.close());
  const reads = state.reads.length;
  await bench.live();
  assert.equal(state.reads.length - reads, 1, "without an open session a folded computer is not read");
  await bench.press(mill);
  await tab.until("the session", () => document.querySelector(".agent-row"));
  assert.deepEqual(tab.problems, []);
});

/** Session one beside stay on Mill, and other on Ridge, with quiet ones shown and the details of one open. `extra` computers push Ridge onto the next page. */
async function openedOnMill(hasWork, extra = 0) {
  const session = agent("one"), stay = agent("stay"), other = agent("other", {machine_id: "ridge"}), more = Array.from({length: extra}, (_, at) => agent(`f${at}`, {machine_id: `n${at}`}));
  const place = () => {
    const at = (id, label) => computer(id, label, [session, stay, other].filter(row => row.machine_id === id && row.lifecycle === "current"));
    state.computers = [at("mill", "Mill"), ...more.map(row => computer(row.machine_id, row.machine_id, [row])), at("ridge", "Ridge")];
  };
  await bench.open("agents", {sessions: [session, stay, other, ...more]}, {hasWork});
  place();
  await bench.press("scope:quiet");
  if (!hasWork) await bench.press(mill);
  await bench.press(one);
  await bench.press("session:details");
  await tab.run(() => { window.firstButtons = [...document.querySelectorAll(".computer-changes button")]; });
  assert.deepEqual((await details()).targets, ["mill", "mill", "mill"]);
  return {session, stay, place, move: () => { Object.assign(session, {machine_id: "ridge", label: "Moved one"}); place(); }};
}
const ended = `${mill}:ended`, read = async key => { await bench.press(key); await tab.until("the list", wanted => window.page.parts.get(wanted.replace(":retry", ""))?.isLoading === false, key); };
/** A live change whose list of computers is answered, while its other two reads are under way. `end` is what comes of it. */
async function rosterFirst() {
  state.held = [];
  const end = bench.live();
  await bench.holds(3);
  bench.release("roster");
  await tab.until("the computers", () => !window.page.list.isLoading);
  return {end};
}
const nothing = async words => assert.deepEqual([(await details()).targets, await pressedAll()], [[], []], words);

for (const hasWork of [false, true]) {
  for (const isFailing of [false, true]) {
    test(`a list that ${isFailing ? "failed" : "lacks the session"} keeps its word after it is folded, ${hasWork ? "with" : "without"} the work view`, {skip}, async () => {
      const {move} = await openedOnMill(hasWork);
      move();
      if (isFailing) failing("include_ended");
      for (const key of isFailing ? [ended, `${ended}:retry`, `${ended}:retry`] : [ended]) await read(key);
      await nothing("the answer is there");
      const reads = state.reads.length;
      await bench.press(ended);
      await nothing("folded");
      await tab.run(() => window.page.close());
      await bench.press(one);
      await bench.press("session:details");
      await nothing("closed and opened again");
      assert.deepEqual(state.reads.slice(reads).filter(path => !path.includes("/received")), [], "nothing was read since");
      failing("nothing");
      assert.equal(await bench.live(), "current");
      assert.deepEqual([(await details()).targets, await pressedAll()], hasWork ? [["ridge", "ridge", "ridge"], ["grant ridge", "rename ridge", "revoke ridge"]] : [[], []]);
      assert.deepEqual(tab.problems, []);
    });
  }
}

test("a failure that is folded away blocks until a newer read finds the session, and the page says so", {skip}, async () => {
  await openedOnMill(false);
  failing("include_ended");
  await read(ended);
  assert.equal(await bench.live(), "TemporaryReadFailure");
  await nothing("Mill itself was read again, and one of its lists still fails");
  await bench.press(ended);
  await nothing("folded");
  assert.match((await bench.text("#detail")).join(), /This computer is not confirmed right now\. Refresh to check it again/);
  failing("nothing");
  assert.equal(await bench.live(), "current");
  assert.deepEqual([(await details()).targets, await pressedAll()], [["mill", "mill", "mill"], ["grant mill", "rename mill", "revoke mill", "grant mill", "rename mill", "revoke mill"]]);
  assert.doesNotMatch((await bench.text("#detail")).join(), /not confirmed/);
});

test("the row of a computer counts before its lists come, and the next page brings the new computer", {skip}, async () => {
  const {move} = await openedOnMill(true, 49);
  await read(ended);
  move();
  const live = await rosterFirst();
  await nothing("Mill has only stay, and its list of ended ones is under way");
  bench.release("", true);
  assert.equal(await live.end, "current");
  await nothing("no list has it");
  await bench.press("roster:more");
  await tab.until("Ridge", () => document.getElementById("detail-heading").textContent === "Moved one");
  assert.deepEqual([(await details()).targets, await pressedAll()], [["ridge", "ridge", "ridge"], ["grant ridge", "rename ridge", "revoke ridge"]]);
});

test("a session that leaves an empty computer behind is certain on the new one after the same live change", {skip}, async () => {
  const session = agent("one"), other = agent("other", {machine_id: "ridge"});
  await bench.open("agents", {computers: [computer("mill", "Mill", [session]), computer("ridge", "Ridge", [other])], sessions: [session, other]}, {hasWork: false});
  for (const key of [mill, ridge, one, "session:details"]) await bench.press(key);
  session.machine_id = "ridge";
  Object.assign(state, {computers: [computer("ridge", "Ridge", [session, other])], held: []});
  const live = bench.live();
  await bench.holds(4);
  bench.release("machine_id=ridge");
  await tab.until("Ridge", () => window.page.panel.agent.machine_id === "ridge");
  assert.deepEqual((await details()).targets, [], "Mill still has it");
  bench.release("", true);
  assert.equal(await live, "current");
  assert.deepEqual((await details()).targets, ["ridge", "ridge", "ridge"]);
});

test("what is known about a session goes with its project and with the page", {skip}, async () => {
  const known = () => tab.run(key => window.page.lookUp(key), one);
  await openedOnMill(true);
  assert.equal((await known()).isCertain, true);
  await tab.run(() => { window.app.state.projects = window.app.state.projects.filter(({id}) => id !== "alpha"); return window.page.applyGrants(); });
  assert.equal(await known(), null);
  await openedOnMill(true);
  await tab.run(() => window.page.clear());
  assert.equal(await known(), null);
});

test("a button that was kept from one project does nothing for a computer of another one with the same ID", {skip}, async () => {
  const mills = ["alpha", "beta"].map(project => computer("mill", `Mill of ${project}`, [agent("one", {project_id: project})], {project_id: project}));
  await bench.open("agents", {computers: mills});
  for (const key of [one, "session:details"]) await bench.press(key);
  await tab.run(() => { window.firstButtons = [...document.querySelectorAll(".computer-changes button")]; });
  for (const key of ['session:["beta","one"]', "session:details"]) await bench.press(key);
  await tab.run(() => { for (const node of window.firstButtons) node.click(); });
  assert.deepEqual(await bench.asked(), []);
  for (const words of changes) await bench.pressWords(words, "#detail");
  assert.deepEqual(await bench.asked(), ["grant", "rename", "revoke"].map(kind => ["computer", kind, {project: "beta", machine: "mill"}]));
});

test("without the work view a new number of sessions is a doubt until the list of that computer comes", {skip}, async () => {
  const {stay, place, move} = await openedOnMill(false);
  for (const change of [() => { stay.machine_id = "ridge"; place(); }, move]) {
    change();
    const live = await rosterFirst();
    await nothing("somebody left Mill");
    bench.release("", true);
    assert.equal(await live.end, "current");
    assert.deepEqual((await details()).targets, change === move ? [] : ["mill", "mill", "mill"]);
  }
});

/**
 * Runs in the page and writes down what every list says after each read, from the lists alone and without the page's own rule. `mayChange(machine)` tells why its buttons may
 * not be there: since the last answer that had the session on that computer another one failed, lacked it or had it elsewhere, or a list like that was folded.
 */
function keepBook() {
  const {page} = window, settle = page.settle.bind(page), last = new Map(), good = new Map(), bad = new Map(), isIt = row => row.id === "one", machines = ["mill", "ridge", "harbor"];
  const ownOf = key => JSON.parse(key.slice(key.indexOf("["), key.indexOf("]") + 1))[1], elsewhere = machine => row => isIt(row) && row.machine_id !== machine;
  let at = 0, lists = new Map();
  const doubt = (why, which = () => true) => { for (const machine of machines.filter(which)) bad.set(machine, {at: at += 1, why}); };
  const found = (rows, isWhole, own, name) => {
    const row = rows.find(isIt);
    if (row) good.set(row.machine_id, at += 1);
    if (row) doubt(`${name} has it on ${row.machine_id}`, machine => machine !== row.machine_id);
    else if (isWhole) doubt(`${name} lacks it`, machine => machine === own);
  };
  const readRoster = ({rows, next}, old = []) => {
    for (const row of rows.filter(one => one.sessions && !old.includes(one))) found(row.sessions, Number(row.session_count) === row.sessions.length, row.id, `the row of ${row.id}`);
    if (!next) doubt("the whole list lacks the computer", machine => !rows.some(({id}) => id === machine));
  };
  const readList = (key, list) => {
    const old = last.get(list) ?? {}, isNew = list.isRead && list.rows !== old.rows;
    if (list.error && !old.error) doubt(`${key} failed`);
    if (isNew && key === "roster") readRoster(list, old.rows);
    else if (isNew) found(list.rows, !list.next, ownOf(key), key);
    last.set(list, {rows: list.rows, error: list.error});
  };
  const folded = (key, list) => {
    if (page.parts.get(key) === list || !page.list.rows.some(row => row.id === ownOf(key))) return;
    if (list.error) doubt(`${key} was folded while it failed`);
    doubt(`${key} was folded and had it elsewhere`, machine => list.rows.some(elsewhere(machine)));
  };
  page.settle = () => {
    readList("roster", page.list);
    for (const [key, list] of page.parts) readList(key, list);
    settle();
    for (const [key, list] of lists) folded(key, list);
    lists = new Map(page.parts);
  };
  window.mayChange = machine => {
    const parts = [...page.parts.values()], rows = [...page.list.rows.flatMap(row => row.sessions ?? []), ...parts.flatMap(list => list.rows)];
    if ([page.list, ...parts].some(list => list.error)) return "a list fails";
    if (rows.some(elsewhere(machine))) return "a row has it elsewhere";
    return (good.get(machine) ?? 0) > (bad.get(machine)?.at ?? 0) ? null : bad.get(machine)?.why ?? "nothing had it there";
  };
  window.kept = new Set();
}

/** A round of its own for each number, always the same one. */
const dice = seed => () => {
  let t = (seed += 0x6D2B79F5);
  t = Math.imul(t ^ (t >>> 15), t | 1);
  t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
};
const [rounds, first] = [process.env.AGENTS_ROUNDS ?? 16, process.env.AGENTS_FIRST_ROUND ?? 1].map(Number), machines = ["mill", "ridge", "harbor"];
const nap = ms => new Promise(done => setTimeout(done, ms));

async function randomRound(seed) {
  const roll = dice(seed), pick = list => list[Math.floor(roll() * list.length)], session = agent("one"), others = machines.map(id => agent(`stay-${id}`, {machine_id: id})), hasWork = roll() < 0.5, log = [`round ${seed}`, hasWork ? "work" : "older"];
  const place = () => { state.computers = machines.map(id => computer(id, id, [session, ...others].filter(row => row.machine_id === id && row.lifecycle === "current"))); };
  const click = words => tab.run(wanted => { [...document.querySelectorAll("#main button")].find(node => node.checkVisibility() && new RegExp(wanted).test(node.dataset.key ?? ""))?.click(); }, words);
  const details = () => tab.run(() => { if (!document.querySelector(".proofs")) document.querySelector("[data-key='session:details']")?.click(); });
  await bench.open("agents", {sessions: [session, ...others], pageRows: roll() < 0.3 ? 2 : 50}, {hasWork});
  place();
  await tab.run(keepBook);
  await bench.press("scope:quiet");
  if (!hasWork) await bench.press(mill);
  await bench.press(one);
  await details();
  state.held = [];
  let moves = 0;
  const acts = {
    move: () => { Object.assign(session, {machine_id: pick(machines.filter(id => id !== session.machine_id)), label: `Session one${">".repeat(moves += 1)}`}); place(); },
    live: () => tab.run(() => { void window.live(); }),
    fail: () => failing(pick(["machine_id=mill", "machine_id=ridge", "include_ended", "/v1/agents?", "roster"])),
    mend: () => failing("nothing"),
    ended: () => click(`^machine:.*${pick(machines)}"\\]:ended$`), fold: () => click(`^machine:.*${pick(machines)}"\\]$`), retry: () => click(`^machine:.*${pick(machines)}.*:retry$`), more: () => click("^roster:more$"),
    again: async () => { if (roll() < 0.5) await tab.run(() => window.page.close()); await click('^session:.*"one"'); },
    answer: async () => { state.held.splice(Math.floor(roll() * state.held.length), 1)[0]?.(); await nap(3); },
    all: async () => { state.held.splice(0).forEach(answer => answer()); await nap(5); },
  };
  const names = [...Object.keys(acts), "ended", "ended", "fold", "live", "all", "all", "all", "all", "answer", "answer"];
  const looked = async () => {
    await details();
    const wrong = await tab.run(() => {
      const now = [...document.querySelectorAll(".computer-changes button")];
      for (const node of now) window.kept.add(node);
      for (const node of window.kept) node.click();
      return [...new Set([...now.map(node => JSON.parse(node.dataset.key.slice(node.dataset.key.indexOf("[")))[1]), ...window.asked.splice(0).map(([, , {machine}]) => machine)])].map(machine => [machine, window.mayChange(machine)]).find(([, why]) => why) ?? null;
    });
    assert.equal(wrong, null, `${log.join(" ")}: ${wrong?.join(", though ")}`);
  };
  for (let step = 0; step < 22; step += 1) {
    log.push(pick(names));
    await acts[log.at(-1)]();
    await looked();
  }
  failing("nothing");
  await acts.all();
  state.held = null;
  assert.equal(await bench.live(), "current", log.join(" "));
  await looked();
  const {isListed, targets} = await tab.run(() => ({isListed: Boolean(window.page.panel.agent && window.page.panel.isListed), targets: [...document.querySelectorAll(".computer-changes button")].map(node => JSON.parse(node.dataset.key.slice(node.dataset.key.indexOf("[")))[1])}));
  assert.deepEqual(targets, isListed ? Array(3).fill(session.machine_id) : [], `${log.join(" ")}: all is read`);
  assert.deepEqual(tab.problems, []);
  return isListed;
}

test("no order of moves, folds, failures and late answers gives a button for a computer that is in doubt", {skip}, async t => {
  let listed = 0;
  for (let seed = first; seed < first + rounds; seed += 1) listed += Number(await randomRound(seed));
  assert.ok(listed > rounds / 4, `${listed} of ${rounds} rounds end with buttons`);
  t.diagnostic(`${rounds} rounds, ${listed} of them end with buttons`);
});
