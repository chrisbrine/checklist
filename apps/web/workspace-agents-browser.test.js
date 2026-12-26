/* The Agents page in a real browser: what one press shows, what a live change leaves alone, and what must be gone when a project goes away. */
import assert from "node:assert/strict";
import {test} from "node:test";
import {agent, computer, minutesAgo, received, skip, useBench, work} from "./workspace-agents-bench.test.js";

const one = 'session:["alpha","one"]', two = 'session:["alpha","two"]', mill = 'machine:["alpha","mill"]', full = "First line.\n\n  <script>window.bad = 1</script> & the end.";
const note = (id, more) => received(id, {task_id: "t1", task_key: "HL-1", task_title: "Paint the pier", status_category: "active", ...more});
let bench, tab, state;
useBench(given => { ({bench, tab, state} = given); });

const fleet = () => ({
  computers: [computer("mill", "Mill", [agent("one", {work: [work("HL-1", "Paint the pier")]}), agent("two", {work: [work("HL-2", "Check the pier", {role: "reviewer"})]}), agent("three", {activity: "quiet"})]),
    computer("unknown", "Host identity unavailable", [agent("four", {machine_id: null, observation: "unknown", last_contact: null})], {name_source: "derived"}),
    computer("mill", "Mill", [agent("one", {project_id: "beta", label: "Same ID elsewhere"})], {project_id: "beta"})],
  received: [note("a", {message_id: "long", text_preview: "First line.", truncated: true}), note("b", {delivery_state: "acknowledged", acknowledged_at: minutesAgo(3)}), received("c"), note("d", {task_id: "t9", task_key: "HL-9", task_title: "Old work", status_category: "done", delivery_state: "fenced"})],
  texts: {long: full},
});
const openOne = async (given = fleet(), how) => {
  await bench.open("agents", given, how);
  await bench.press(one);
  await tab.until("the notes", () => document.querySelector(".note-group, .panel-part .trouble"));
};
const top = item => tab.run(wanted => [...document.querySelectorAll("[data-item]")].find(node => node.dataset.item === wanted).getBoundingClientRect().top, item);
const memory = () => tab.run(() => document.documentElement.outerHTML + JSON.stringify([window.page.list, window.page.panel.agent, window.page.panel.notes, [...window.page.panel.texts], [...window.page.parts]], (key, value) => (key === "app" ? undefined : value)));

test("sessions stand by project and computer, those without a verified computer apart, and no heading repeats", {skip}, async () => {
  await bench.open("agents", fleet());
  assert.deepEqual(await bench.text("#list h2, #list h3, #list .agent-name .title"), ["Harbor lights", "Mill 2 active", "Session one", "Session two", "Unknown computer 1 active", "Session four", "Paper lanterns", "Mill 1 active", "Same ID elsewhere"]);
  assert.deepEqual(await bench.text("#list .state"), ["Working", "Reviewing", "Active", "Active"]);
  await tab.run(() => { const pick = document.querySelector(".pick"); pick.focus(); pick.value = "beta"; pick.dispatchEvent(new Event("change", {bubbles: true})); });
  await tab.until("one project", () => document.querySelectorAll(".agent-row").length === 1);
  assert.deepEqual(await bench.text("#list h2, #list h3"), ["Mill 1 active"], "the chosen project stands in the choice and not a second time");
  assert.equal(await bench.focused(), "scope:project");
});

test("one press shows work and notes together, the next one the whole text, and reading acknowledges nothing", {skip}, async () => {
  await openOne();
  assert.deepEqual(await bench.text("#detail h2, #detail h3, #detail h4"), ["Session one", "Current work", "Received", "HL-1 · Paint the pier", "No ticket", "History 1 note", "Details"]);
  assert.deepEqual(await bench.text("#detail .note-state"), ["Queued", "Acknowledged", "Queued"]);
  assert.equal(await tab.run(() => document.querySelector(".note-text")), null);
  const before = state.reads.length;
  await bench.press("note:a");
  await tab.until("the whole text", () => document.querySelector(".note-text")?.textContent.includes("the end"));
  assert.equal(await tab.run(() => document.querySelector(".note-text").textContent), full, "every character is there");
  assert.equal(await tab.run(() => typeof window.bad), "undefined", "markup in a note is text");
  await bench.press("note:b");
  assert.deepEqual(state.reads.slice(before).map(path => new URL(path, "http://x").searchParams.get("message_id")), ["long"], "a note that was not cut needs no read");
  assert.deepEqual(await bench.text("#detail .note-state"), ["Queued", "Acknowledged", "Queued"]);
  await bench.press("received:history");
  assert.deepEqual(await bench.text("#detail h5, #detail .fold-part .note-state"), ["HL-9 · Old work", "Fenced"]);
  assert.deepEqual(tab.problems, []);
});

test("a live change keeps the session, the open parts, a marked text, the focus and the place of the list", {skip}, async () => {
  const given = fleet(), more = Array.from({length: 40}, (_, at) => agent(`x${at}`, {label: `Helper ${at}`}));
  given.computers[0] = computer("mill", "Mill", [...given.computers[0].sessions, ...more]);
  await openOne(given);
  await bench.press("note:a");
  await tab.until("the whole text", () => document.querySelector(".note-text")?.textContent.includes("the end"));
  await tab.run(() => {
    const text = document.querySelector(".note-text").firstChild;
    getSelection().setBaseAndExtent(text, 0, text, 5);
    document.getElementById("main").scrollTop = 1500;
    [...document.querySelectorAll(".agent-row")].find(node => node.dataset.key.includes("x20")).focus({preventScroll: true});
  });
  const place = await top('session:["alpha","x20"]');
  given.computers[0].sessions.splice(1, 0, agent("new1"), agent("new2", {work: [work("HL-7", "A new one"), work("HL-8", "And another")]}));
  given.computers[0].session_count = String(given.computers[0].sessions.length);
  given.received.unshift(note("e", {text_preview: "Newest"}));
  state.version += 1;
  assert.equal(await bench.live(), "current");
  assert.equal((await bench.text(".agent-row .title")).includes("Session new2"), true);
  assert.ok(place > 100 && place < 800, `the row is on the screen, at ${place}`);
  assert.ok(Math.abs(await top('session:["alpha","x20"]') - place) < 1, "the row stands where it was");
  assert.equal(await bench.focused(), 'session:["alpha","x20"]');
  assert.equal(await tab.run(() => getSelection().toString()), "First");
  assert.equal(await tab.run(() => document.querySelector(".agent-row[aria-current]").dataset.key), one);
  assert.equal((await bench.text(".note-text"))[0].includes("the end"), true);
  assert.equal((await bench.text(".note-preview"))[0], "Newest");
});

test("the focus of a row that goes away moves to its neighbor, and an open session stays although the list has it no more", {skip}, async () => {
  const given = fleet();
  await openOne(given);
  await tab.run(key => [...document.querySelectorAll("[data-key]")].find(node => node.dataset.key === key).focus(), one);
  given.computers[0].sessions.splice(0, 1);
  given.computers[0].session_count = "2";
  assert.equal(await bench.live(), "current");
  assert.equal(await bench.focused(), two);
  assert.match((await tab.run(() => window.said)).at(-1), /no longer listed/);
  assert.match((await bench.text("#detail-body"))[0], /not in the list any more.*Paint the pier/);
  given.received.find(({id}) => id === "d").status_category = "active";
  await bench.live();
  assert.deepEqual((await bench.text("#detail h4")).slice(0, 3), ["HL-1 · Paint the pier", "HL-9 · Old work", "No ticket"], "a ticket that was opened again leaves History");
});

test("nothing of a project stays after its grant ends, also not from an answer that is still under way", {skip}, async () => {
  await openOne();
  await bench.press("note:a");
  await tab.until("the whole text", () => document.querySelector(".note-text")?.textContent.includes("the end"));
  state.held = [];
  await tab.run(() => { window.old = window.live(); });
  await tab.until("the held reads", () => true);
  while (state.held.length < 2) await new Promise(done => setTimeout(done, 10));
  const {held} = state, late = held.splice(0), isGone = async when => {
    assert.deepEqual(await bench.text("#list h2, #list .title"), ["Paper lanterns", "Same ID elsewhere"], when);
    const left = await memory();
    for (const word of ["Session one", "Paint the pier", "First line", "Session two"]) assert.equal(left.includes(word), false, `${word} ${when}`);
  };
  await tab.run(() => { window.app.state.projects = window.app.state.projects.filter(({id}) => id !== "alpha"); window.done = window.page.applyGrants(); });
  await isGone("at once, before anything is read again");
  for (const answer of late) answer();
  await tab.run(() => window.old);
  await isGone("after the late answers");
  state.held = null;
  state.computers = state.computers.filter(row => row.project_id !== "alpha");
  for (const answer of held) answer();
  await tab.run(() => window.done);
  await isGone("after the new read");
  assert.equal(await bench.focused(), "main-heading");
});

test("a chosen project that goes away gives way to all projects", {skip}, async () => {
  await bench.open("agents", fleet());
  await tab.run(() => window.page.enter("alpha"));
  await tab.run(() => { window.app.state.projects = window.app.state.projects.filter(({id}) => id !== "alpha"); return window.page.applyGrants(); });
  assert.equal(await tab.run(() => window.page.scope.project), null);
  assert.equal(state.reads.at(-1).includes("project_id"), false);
});

test("quiet agents come with one press, ended ones stand apart, and a long computer is read further", {skip}, async () => {
  const given = fleet();
  given.sessions = [...Array.from({length: 60}, (_, at) => agent(`s${at}`)), agent("gone", {label: "Finished one", lifecycle: "ended"})];
  given.computers[0].session_count = "61";
  await bench.open("agents", given);
  await bench.press(`${mill}:all`);
  await tab.until("one page", () => document.querySelectorAll(".agent-row").length >= 50);
  await bench.press(`${mill}:more`);
  await tab.until("all of them", () => document.querySelectorAll(".agent-row").length >= 60);
  assert.equal((await bench.text(".agent-row .title")).includes("Finished one"), false);
  await bench.press("scope:quiet");
  await bench.press(`${mill}:ended`);
  await bench.press(`${mill}:ended:more`);
  await tab.until("the ended one", () => document.body.innerText.includes("Finished one"));
  assert.equal(await tab.run(() => document.querySelector("[role=switch]").getAttribute("aria-checked")), "true");
  assert.ok((await bench.text(".fold-quiet .state")).every(word => word === "Ended"));
  await bench.press(mill);
  assert.equal(state.reads.some(path => path.includes("include_quiet=true")), true);
  const before = state.reads.length;
  await bench.live();
  assert.equal(state.reads.slice(before).length, 1, "what is folded away is not read");
});

test("a server without the work view gives its plain list, and a computer opens with one press", {skip}, async () => {
  await bench.open("agents", {...fleet(), sessions: [agent("one", {activity: undefined, last_contact: undefined})]}, {hasWork: false});
  assert.deepEqual(await bench.text("#list .agent-row"), []);
  await bench.press(mill);
  await tab.until("the session", () => document.querySelector(".agent-row"));
  assert.deepEqual(await bench.text(".agent-row .state"), ["Connected"]);
  assert.equal(state.reads.some(path => path.includes("view=")), false);
});

test("the keyboard opens, closes and goes back, and keeps its keys in a text field", {skip}, async () => {
  await openOne(fleet(), {place: "browser"});
  assert.equal(await bench.focused(), "detail-heading");
  await bench.key("Escape");
  assert.equal(await bench.focused(), one);
  assert.equal(await tab.run(() => document.getElementById("detail").checkVisibility()), false);
  await tab.run(key => [...document.querySelectorAll("[data-key]")].find(node => node.dataset.key === key).focus(), mill);
  await bench.key("ArrowLeft");
  assert.equal(await tab.run(() => document.activeElement.getAttribute("aria-expanded")), "false");
  await bench.key("ArrowRight");
  assert.deepEqual([await bench.focused(), await tab.run(() => document.activeElement.getAttribute("aria-expanded"))], [mill, "true"]);
  await bench.press(one);
  await bench.press("session:send");
  for (const letter of "Hi") await bench.key(letter);
  await bench.key("Escape");
  await bench.live();
  assert.deepEqual(await tab.run(() => [document.activeElement.tagName, document.activeElement.value]), ["TEXTAREA", "Hi"], "Escape in a field keeps the note, and so does a live change");
  await bench.press("message:one:submit");
  await tab.until("the empty field", () => document.querySelector("textarea").value === "");
  assert.deepEqual(await bench.asked(), [["send", "one", "Hi"]]);
});

test("each way out names its exact target, and what this place cannot do has no button", {skip}, async () => {
  await openOne();
  for (const key of ["tickets:alpha", "work:ticket:ticket-HL-1", "work:list", "session:send", 'group:["alpha","t1"]:send', 'group:["alpha","t1"]', "session:details", "computer:revoke"]) await bench.press(key);
  assert.deepEqual(await bench.asked(), [["project", "alpha"], ["ticket", "alpha", "ticket-HL-1"], ["work", "alpha", "one"], ["note", {project: "alpha", session: "one", ticket: null}], ["note", {project: "alpha", session: "one", ticket: "t1"}], ["ticket", "alpha", "t1"],
    ["computer", "revoke", {project: "alpha", machine: "mill"}]]);
  assert.equal(await tab.run(() => document.querySelectorAll("a[href]:not(.skip-link)").length), 0, "nothing that was reported is a link");
  await bench.press('session:["alpha","four"]');
  await bench.press("session:details");
  assert.equal((await bench.text(".computer-changes")).length, 0, "a computer that is not verified cannot be changed");
  assert.doesNotMatch((await bench.text("#shell"))[0], /T3|Start session/);
  await openOne(fleet(), {place: "none"});
  await bench.press("session:details");
  assert.deepEqual(await bench.text("#detail button:not(.fold-press, #back)"), []);
});

test("a part that fails says so in its place, and one press tries it again", {skip}, async () => {
  const given = {...fleet(), refuse: path => (path.includes("/received") ? 503 : null)};
  await openOne(given);
  assert.match((await bench.text("#detail .trouble"))[0], /temporarily unavailable.*Retry/);
  assert.equal((await bench.text(".work-row")).length, 1, "the work is there without the notes");
  assert.equal(await bench.live(), "TemporaryReadFailure", "the live updates try it again");
  state.refuse = () => null;
  await bench.press("received:retry");
  await tab.until("the notes", () => document.querySelector(".note-group"));
  assert.equal((await bench.text(".trouble")).length, 0);
  state.refuse = path => (path.includes("/received") ? 404 : null);
  assert.equal(await bench.live(), "current", "a session that is gone is no failure to try again");
  assert.equal((await bench.text(".note-group")).length, 0);
  state.refuse = path => (path.includes("roster") ? 503 : null);
  assert.equal(await bench.live(), "TemporaryReadFailure");
  assert.deepEqual(await bench.text("#list .trouble"), [], "after a live change the line of the page says that the rows are old");
  await bench.press("scope:quiet");
  await tab.until("the failure", () => document.querySelector("#list .trouble"));
  assert.ok((await bench.text(".agent-row")).length > 0, "the rows stay");
  state.refuse = () => null;
  await bench.press("roster:retry");
  await tab.until("the quiet one", () => document.body.innerText.includes("Session three"));
  assert.match((await tab.run(() => window.said)).at(-1), /^5 sessions$/);
  state.refuse = path => (path.includes("roster") ? 403 : null);
  assert.equal(await bench.live(), "current");
  assert.match((await bench.text("#list"))[0], /Agent reading is not granted/);
  assert.equal((await bench.text(".agent-row")).length, 0);
});
