import assert from "node:assert/strict";
import {readFileSync, readdirSync} from "node:fs";
import {test} from "node:test";
import {AccessRequired, CapabilityRefused, ReadRefused, TemporaryReadFailure} from "./read.js";
import {paths, projectSelector} from "./routes.js";
import {passesEdge} from "./testing/edge.js";
import {installDom} from "./testing/fake-dom.js";

installDom();
const {ago, dayName, deliveryOf, exactTime, words} = await import("./workspace-agents-pieces.js");
const {PagedList, computerKey, isGone, sessionKey, sources} = await import("./workspace-agents-reads.js");
const {noteGroups} = await import("./workspace-agents-received.js");
const {isCurrent, roleText, stateOf} = await import("./workspace-agents-roster.js");
const {knownFacts} = await import("./workspace-agents-session.js");
const old = await import("./agents-view.js");
const {Unavailable} = await import("./loader.js");

const agent = more => ({id: "s1", project_id: "p1", machine_id: "m1", label: "One", provider: "claude", lifecycle: "current", role: "worker", observation: "observed", activity: "active", ...more});
const doing = (...roles) => stateOf(agent({work: roles.map(role => ({role}))})).word;

test("what a session does comes from its claims, and silence never ends one", () => {
  assert.equal(doing("implementer"), "Working");
  assert.equal(doing("reviewer", "implementer"), "Reviewing");
  assert.equal(doing("orchestrator", "implementer"), "Working", "a claim says more than the lead of a Triage");
  assert.equal(doing("orchestrator"), "Orchestrating");
  assert.equal(stateOf(agent()).word, "Active");
  assert.equal(stateOf(agent({activity: "quiet", last_contact: "2020-01-01T00:00:00Z"})).word, "Quiet");
  assert.equal(stateOf(agent({activity: undefined})).word, "Connected", "a server without the work view says no more than that");
  for (const lifecycle of ["ended", "closed", "revoked"]) {
    assert.equal(isCurrent(agent({lifecycle})), false);
    assert.equal(stateOf(agent({lifecycle, work: [{role: "implementer"}]})).word, words(lifecycle));
  }
  assert.equal(stateOf(agent({stated_role: {role: "reviewer"}})).word, "Active", "what a session says about itself is no work");
  assert.equal(roleText(agent({stated_role: {role: "tester"}})), "Worker · stated: Tester");
});

test("each delivery state has its own word, sign or meaning, and only a recorded time is an acknowledgment", () => {
  const states = ["saved_for_pickup", "queued", "held", "relayed", "failed", "refused", "expired", "fenced", "uncertain"], shown = states.map(state => deliveryOf({delivery_state: state, acknowledged_at: null}));
  const done = deliveryOf({delivery_state: "acknowledged", acknowledged_at: "2026-12-26T10:00:00Z"});
  assert.deepEqual([...shown, done].map(({word}) => word), ["Saved for pickup", "Queued", "Held", "Relayed", "Failed", "Refused", "Expired", "Fenced", "Uncertain", "Acknowledged"]);
  assert.equal(new Set([...shown, done].map(({more}) => more)).size, 10);
  for (const {sign, word} of shown) assert.ok(sign !== "accept" && !/acknowledged/i.test(word), `${word} looks like an acknowledgment`);
  assert.equal(deliveryOf({delivery_state: "acknowledged", acknowledged_at: null}).word, "Acknowledgment not recorded");
  assert.equal(deliveryOf({delivery_state: "delivery_uncertain"}).word, "Uncertain");
  assert.equal(deliveryOf({delivery_state: "not_delivered_binding_stale"}).word, "Failed");
  for (const name of ["new_state", "constructor"]) assert.equal(deliveryOf({delivery_state: name}).word, words(name), "a state that this page does not know is shown as it is");
});

test("times are short, and the exact one has its day, seconds and zone", () => {
  const now = Date.parse("2026-12-26T12:00:00Z"), before = minutes => ago(new Date(now - minutes * 60_000).toISOString(), now);
  assert.deepEqual([0, 5, 59, 60, 23 * 60, 24 * 60, 6 * 24 * 60].map(before), ["Just now", "5 min ago", "59 min ago", "1 h ago", "23 h ago", "1 day ago", "6 days ago"]);
  assert.match(before(40 * 24 * 60), /16/);
  assert.match(before(400 * 24 * 60), /2025/);
  assert.equal(before(-10), exactTime(new Date(now + 600_000).toISOString()), "a time that lies ahead is no past");
  assert.deepEqual([ago(null), ago("soon"), exactTime(undefined)], [null, null, null]);
  assert.match(exactTime("2026-12-26T12:00:07Z"), /2026.*:07/);
  assert.equal(dayName(new Date(now).toISOString(), now), "Today");
  assert.equal(dayName(new Date(now - 24 * 3_600_000).toISOString(), now), "Yesterday");
});

test("notes stand by ticket, those without one last, and a closed ticket comes back when it is opened again", () => {
  const row = (id, task_id, status_category, more) => ({id, project_id: "p1", message_id: "same", task_id, status_category, task_key: task_id && `K-${task_id}`, ...more});
  const rows = [row("1", null), row("2", "9", "active"), row("3", "9", "active"), row("4", "7", "done"), row("5", "9", "active", {project_id: "p2"})], groups = noteGroups(rows, agent());
  assert.deepEqual(groups.open.map(group => [group.name, group.rows.map(({id}) => id)]), [["K-9", ["2", "3"]], ["K-9", ["5"]], [null, ["1"]]], "two copies of a note are two rows, and the same ticket ID in another project is another ticket");
  assert.deepEqual(groups.closed.map(group => group.name), ["K-7"]);
  const again = noteGroups(rows.map(one => (one.id === "4" ? {...one, status_category: "active"} : one)), agent());
  assert.deepEqual([again.open.map(group => group.name), again.closed.length], [["K-9", "K-7", "K-9", null], 0]);
  assert.equal(noteGroups([row("1", "9")], agent({work: [{kind: "ticket", project_id: "p1", id: "9", key: "K-9", title: "Nine"}]})).open[0].title, "Nine", "current work names a ticket that the notes do not name");
  assert.equal(noteGroups([row("1", "9")], agent()).open[0].state, null, "an unknown state stays unknown");
});

test("every fact says how the server knows it", () => {
  const proof = (one, computer) => Object.fromEntries(knownFacts(one, computer).map(([name, value, how]) => [name, [value, how]]));
  const known = proof(agent({last_contact: "2026-12-26T10:00:00Z", stated_role: {role: "tester", note: "Only the colors"}}), {label: "Mill", name_source: "reported", platform: "linux"});
  assert.deepEqual(known.Computer, ["Mill", "reported"]);
  assert.deepEqual(known.Platform, ["Linux", "reported"]);
  assert.deepEqual(known.Environment, [null, "unknown"]);
  assert.equal(known["Last contact"][1], "verified");
  assert.deepEqual([known.Role[1], known["Stated role"]], ["verified", ["Tester · Only the colors", "stated"]]);
  const unknown = proof(agent({machine_id: null, observation: "unknown", last_contact: "2026-12-26T10:00:00Z"}), {label: "https://example.org", name_source: "reported"});
  assert.deepEqual([unknown.Computer, unknown["Last contact"]], [["No verified computer", "unknown"], ["No verified contact", "unknown"]]);
  assert.equal("Stated role" in unknown, false);
  const named = name_source => proof(agent(), {label: "Claimed laptop", name_source}).Computer[1];
  assert.deepEqual([undefined, null, "derived", "constructor", "reported", "verified"].map(named), ["unknown", "unknown", "unknown", "unknown", "reported", "verified"], "a link to a computer does not prove its name");
});

test("the reads have the paths of the contract, and those of an older server pass the edge as it is today", () => {
  const p = projectSelector("p 1"), names = path => [...new URL(path, "http://x").searchParams.keys()].sort();
  const roster = scope => sources.roster(scope, ["p 1", "p2"]);
  assert.equal(roster({project: null, isQuiet: false, hasWork: true}).build(null), "/v1/agents/roster?view=work&limit=50");
  assert.deepEqual(roster({project: null}).scope, {allowed_projects: ["p 1", "p2"]});
  assert.deepEqual(names(roster({project: "p 1", isQuiet: true, hasWork: true}).build("c")), ["cursor", "include_quiet", "limit", "project_id", "view"]);
  const sessions = sources.sessions({project: "p 1", machine: "m 1", isEnded: true, hasWork: false});
  assert.equal(sessions.build(null), `/v1/agents?project_id=${p}&machine_id=m+1&include_ended=true&limit=50`);
  assert.deepEqual(sessions.scope, {project_id: "p 1", machine_id: "m 1"});
  for (const path of [roster({project: "p 1", isQuiet: true}).build("c"), sessions.build("c"), sources.received("p 1", "s 1").build("c")]) assert.ok(passesEdge(path), path);
  assert.equal(sources.received("p 1", "s1").build(null), paths.received("p 1", "s1", null));
});

/** A list of pages behind the reader of the app. `pages` are the rows of each page, and a cursor names one. */
function listOf(pages, options) {
  const asked = [], reader = {page: async (build, cursor, _decoder, _scope, signal) => {
    asked.push(cursor);
    const at = Number(cursor ?? 0), result = typeof pages[at] === "function" ? await pages[at](signal) : pages[at], more = at + 1 < pages.length;
    if (result instanceof Error) throw result;
    return {reset: false, data: {rows: result.map(id => ({id, project_id: "p1"})), has_more: more, next_cursor: more ? String(at + 1) : null}};
  }};
  const app = {reader, run: (lane, read) => lane.run(read)}, list = new PagedList(app, () => ({build: cursor => `/x?cursor=${cursor}`, decoder: "none", scope: {}}), options);
  return {app, list, asked, ids: () => list.rows.map(({id}) => id).join("")};
}

test("a list reads the opened pages again, drops repeats, and keeps its rows when a read fails for now", async () => {
  const pages = [["a", "b"], ["b", "c"], ["d"]], {list, asked, ids} = listOf(pages);
  await list.read();
  assert.deepEqual([ids(), list.next, list.isRead], ["ab", "1", true]);
  await list.more();
  assert.equal(ids(), "abc");
  asked.length = 0;
  await list.read();
  assert.deepEqual([asked, ids()], [[null, "1"], "abc"], "a live change reads both pages");
  pages[1] = new TemporaryReadFailure();
  await assert.rejects(list.read(), TemporaryReadFailure);
  assert.deepEqual([ids(), list.error.constructor, list.isLoading], ["abc", TemporaryReadFailure, false]);
  pages[1] = ["c"];
  await list.read();
  assert.equal(list.error, null);
});

test("what no retry can mend empties a list, and an answer that comes too late changes nothing", async () => {
  const refused = listOf([new Unavailable("agents_read", true)]);
  await refused.list.read();
  assert.deepEqual([refused.ids(), refused.list.error.capability], ["", "agents_read"]);
  const gone = listOf([new ReadRefused(404, "NOT_FOUND")], {isOver: isGone});
  await gone.list.read();
  assert.equal(gone.list.isRead, false);
  await assert.rejects(listOf([new ReadRefused(404, "NOT_FOUND")]).list.read(), ReadRefused, "the list of all agents is read again");
  let release;
  const pages = [() => new Promise(done => { release = () => done(["late"]); })], {list, ids} = listOf(pages), first = list.read();
  const stopped = assert.rejects(first, {name: "AbortError"}), late = release;
  pages[0] = ["new"];
  await list.read();
  late();
  await stopped;
  assert.equal(ids(), "new");
});

test("a refusal empties a list before anybody hears of it, and its cursor never outlives its scope", async () => {
  const seen = [], pages = [["a"], ["b"]], {list, asked, ids} = listOf(pages, {onDenied: error => seen.push([error.constructor.name, ids(), list.next])});
  await list.read();
  list.renew();
  await list.more();
  assert.deepEqual([asked, list.next], [[null], null], "without a cursor there is no further page to ask for");
  pages[0] = new CapabilityRefused();
  await list.read();
  assert.deepEqual(seen, [["CapabilityRefused", "", null]]);
  pages[0] = new AccessRequired();
  await assert.rejects(list.read(), AccessRequired);
  assert.equal(seen.at(-1)[0], "AccessRequired");
});

test("an answer that was cut off is an interruption, also when it looks like the end of the session", async () => {
  const seen = [], {list} = listOf([signal => new Promise((_done, fail) => { signal.addEventListener("abort", () => fail(new AccessRequired())); })], {onDenied: error => seen.push(error)});
  const read = assert.rejects(list.read(), {name: "AbortError"});
  list.abort();
  await read;
  assert.deepEqual(seen, []);
});

test("an answer from before a change of the scope is given up, and the same read begins again", async () => {
  let ended = 0;
  const pages = [signal => new Promise((_done, fail) => { signal.addEventListener("abort", () => { ended += 1; pages[0] = ["new"]; fail(signal.reason); }); })], {list, asked, ids} = listOf(pages), read = list.read();
  list.renew();
  await read;
  assert.deepEqual([ended, ids(), asked, list.isRunning], [1, "new", [null, null], false]);
  const {number} = list;
  await list.read();
  assert.ok(list.number > number, "a newer read has a higher number");
});

test("a press on more while the list is read again waits for that read and ends none", async () => {
  let release;
  const pages = [["a"], ["b"], ["c"]], {list, asked, ids} = listOf(pages);
  await list.read();
  pages[0] = () => new Promise(done => { release = () => done(["a"]); });
  const running = list.read(), more = list.more();
  release();
  await Promise.all([running, more]);
  assert.deepEqual([asked, ids()], [[null, null, "1"], "ab"]);
});

test("a row that the reader has open is read again, also when it moved to a later page", async () => {
  const pages = [["a", "b"]], {list, ids} = listOf(pages, {needs: () => ["b"]});
  await list.read();
  pages.splice(0, 1, ["new", "a"], ["b"]);
  await list.read();
  assert.equal(ids(), "newab");
});

test("a list that changes with every page is read a few times and no more", async () => {
  const {app, list, asked} = listOf([["a"], ["b"]]), {page} = app.reader;
  app.reader.page = async (...given) => ({...await page(...given), reset: true, data: {rows: [{id: "a", project_id: "p1"}], has_more: true, next_cursor: "1"}});
  await list.read();
  await list.more();
  assert.ok(asked.length < 12, `${asked.length} reads`);
});

test("a computer is certain only while the last read of each list that knows it went well", () => {
  const page = new old.AgentsPage({state: {projects: []}}), failed = new TemporaryReadFailure("later"), ended = agent({lifecycle: "ended"}), moved = agent({machine_id: "m2"});
  const m1 = computerKey({project_id: "p1", id: "m1"}), m2 = computerKey({project_id: "p1", id: "m2"}), list = (number, rows, more) => ({number, rows, error: null, next: null, ...more});
  const known = (parts, error = null) => {
    page.list = {rows: [], number: 1, error};
    page.parts = new Map(parts);
    const {agent: {machine_id: machine}, number, isCertain} = page.lookUp(sessionKey(agent())) ?? {agent: {}};
    return machine ? `${machine} of ${number}${isCertain ? "" : "?"}` : "nowhere";
  };
  for (const [name, wanted, ...given] of [
    ["no list has it", "nowhere", [[m1, list(2, [])]]],
    ["one list, read well", "m1 of 2", [[m1, list(2, [agent()])]]],
    ["one list that failed", "m1 of 2?", [[m1, list(2, [agent()], {error: failed})]]],
    ["the list of all computers failed", "m1 of 2?", [[m1, list(2, [agent()])]], failed],
    ["two lists that agree", "m1 of 3", [[m1, list(2, [agent()])], [`${m1}:ended`, list(3, [agent()])]]],
    ["one of two that agree failed", "m1 of 3?", [[m1, list(2, [agent()], {error: failed})], [`${m1}:ended`, list(3, [agent()])]]],
    ["a list of its computer without it failed", "m1 of 3?", [[m1, list(2, [], {error: failed})], [`${m1}:ended`, list(3, [agent()])]]],
    ["a list of another computer without it failed", "m1 of 3", [[m2, list(2, [], {error: failed})], [m1, list(3, [agent()])]]],
    ["an older list has it elsewhere", "m2 of 3?", [[m1, list(2, [agent()])], [m2, list(3, [moved])]]],
    ["an older list that failed has it elsewhere", "m2 of 3?", [[m1, list(2, [agent()], {error: failed})], [m2, list(3, [moved])]]],
    ["a newer list lacks it", "m1 of 2?", [[`${m1}:ended`, list(2, [agent()])], [m1, list(3, [])]]],
    ["a newer list lacks it so far", "m1 of 2", [[`${m1}:ended`, list(2, [agent()])], [m1, list(3, [], {next: "c"})]]],
    ["it ended, so the list of the others lacks it", "m1 of 2", [[`${m1}:ended`, list(2, [ended])], [m1, list(3, [])]]],
  ]) assert.equal(known(...given), wanted, name);
});

test("the style sheets of both pages change no part of another page", () => {
  const read = name => readFileSync(new URL(name, import.meta.url), "utf8"), isOwn = name => /^workspace-a|^agents-view/.test(name);
  const names = text => text.match(/(?<=\.)[a-z][a-z-]*/g) ?? [], css = ["workspace-agents.css", "workspace-activity.css"].map(read).join("").replaceAll(/\/\*[^]*?\*\//g, "");
  const first = [...css.matchAll(/(?:^|[}\n])\s*(\.[^{}@]+)\{/g)].flatMap(([, selectors]) => selectors.split(/,(?![^(]*\))/)).filter(selector => !selector.includes("[data-surface")).map(selector => names(selector)[0]);
  const others = readdirSync(new URL(".", import.meta.url)).filter(name => name.endsWith(".js") && !name.endsWith(".test.js") && !isOwn(name)).map(read).join("");
  const used = new Set([...others.matchAll(/className: ?[`"']([^`"']*)/g)].flatMap(([, list]) => list.split(/\s+/)));
  assert.ok(first.includes("agent-row") && used.has("round-head"), "both sides are read");
  assert.deepEqual([...new Set(first)].filter(name => used.has(name)), []);
});

test("the page before this one still works, and both name a row by the same key", () => {
  assert.deepEqual(["AgentsPage", "Roster", "machineKey", "receivedView", "rosterView"], Object.keys(old).sort());
  assert.equal(old.machineKey({project_id: "p1", id: "m1"}), 'machine:["p1","m1"]');
  assert.equal(computerKey({project_id: "p1", id: "m1"}), old.machineKey({project_id: "p1", id: "m1"}));
  assert.equal(sessionKey(agent()), 'session:["p1","s1"]');
});
