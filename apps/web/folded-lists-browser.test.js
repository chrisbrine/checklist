import assert from "node:assert/strict";
import {after, before, beforeEach, test} from "node:test";
import {wait} from "./testing/browser.js";
import {makeTicket} from "./testing/facets-fixture.js";
import {TakePage, skip} from "./testing/take-page.js";

/* CL-881: the server gives the Triages with all their members first, and the page folds them. So a list of ten pages can be lower than the window.
 * After a change that names no ticket all loaded pages, the Triages and the owner's place stay. The three lists have the sizes of 24 December 2026. */
const project = "project-one", sizes = {desktop: {width: 1440, height: 900}, phone: {width: 390, height: 844, isPhone: true}};
const lists = {
  "Heir to the Darklord": {triages: 10, members: 113, loose: 2, place: "Tickets"},
  Wansuuga: {triages: 16, members: 147, loose: 1, place: "Tickets"},
  "All Tickets": {triages: 80, members: 460, loose: 10, place: "All Tickets"},
  "a list with many loose tickets": {triages: 80, members: 460, loose: 240, place: "All Tickets"},
};
let page, tab, state;

before(async () => { if (!skip) { page = await TakePage.start(); ({tab, state} = page); } });
after(() => page?.stop());
beforeEach(() => page?.calm());

function units({triages, members, loose}) {
  const groups = Array.from({length: triages}, (_, at) => ({id: `g${at}`, project_id: project, key: `T${at}`, name: `Pass ${at}`, purpose: "", revision: "1", archived: false, status_state: "uniform", status_name: "Queued", orchestrator: null}));
  const ticket = (n, triage_id) => ({kind: "ticket", ticket: makeTicket(n, {project_id: project, triage_id, epic_id: null})});
  const inside = groups.map((_, at) => Array.from({length: Math.floor((members + at) / triages)}, (_member, n) => ticket(at * 100 + n + 1, `g${at}`)));
  return [...groups.flatMap((triage, at) => [{kind: "triage", triage: {...triage, member_count: String(inside[at].length)}}, ...inside[at]]), ...Array.from({length: loose}, (_, n) => ticket(9000 + n))];
}

const scroller = share => tab.run(part => {
  const pane = document.querySelector("#main"), box = getComputedStyle(pane).overflowY === "auto" ? pane : document.documentElement;
  if (part !== null) box.scrollTop = (box.scrollHeight - box.clientHeight) * part;
}, share);
/** What the owner sees: the summary, how many Triages there are, and the first three rows in the window with their places. */
const seen = () => tab.run(() => {
  const rows = [...document.querySelectorAll(".triage, .row.ticket")].map(node => [node.querySelector(".title, button > span:not(.chevron)").textContent, Math.round(node.getBoundingClientRect().top), node]);
  return {says: document.querySelector("#list .summary").textContent, triages: document.querySelectorAll(".triage").length, rows: rows.filter(([, top]) => top > 120 && top < innerHeight).slice(0, 3).map(([title, top]) => [title, top])};
});

async function opened({place, ...counts}, size) {
  state.units = units(counts);
  const all = `${counts.members + counts.loose} tickets`;
  await page.open([], size);
  await page.press(place === "Tickets" ? "#tabs button" : "#workspace-nav button", place);
  await tab.until("the tickets", () => document.querySelector(".triage"));
  for (let turn = 0; turn < 60 && (await seen()).says !== all; turn += 1) { await scroller(1); await wait(50); }
  assert.equal((await seen()).says, all, "every page is loaded");
}

/** One member of a folded Triage leaves the list. Nothing else on the screen may change. */
async function change() {
  const at = state.units.findLastIndex(unit => unit.ticket?.triage_id), asked = state.asked, before = await seen(), count = Number.parseInt(before.says, 10) - 1;
  state.units = state.units.toSpliced(at, 1);
  state.version += 1;
  state.change("tickets");
  await tab.until("the new number", words => document.querySelector("#list .summary").textContent.startsWith(words), `${count} tickets`);
  await wait(100);
  assert.deepEqual(await seen(), {...before, says: `${count} tickets`});
  assert.ok(state.asked - asked <= Math.ceil(state.units.length / 50) + 1, `${state.asked - asked} pages asked`);
}

test("a visible tail loads through several folded pages without scrolling or pressing Load more", {skip}, async () => {
  state.units = units({triages: 2, members: 160, loose: 1});
  await page.open([], sizes.desktop);
  await page.press("#tabs button", "Tickets");
  await tab.until("all folded pages", () => document.querySelector("#list .summary")?.textContent === "161 tickets");
  assert.equal((await seen()).triages, 2);
  assert.equal(await tab.run(() => document.querySelector("#load-more").hidden), true);
  assert.match((await page.texts("#list .row.ticket"))[0], /Ticket 9000/);
});

for (const [name, counts] of Object.entries(lists)) {
  for (const [kind, size] of Object.entries(sizes)) {
    test(`${name} on a ${kind}: the loaded pages, the Triages and the place stay, folded and unfolded`, {skip}, async () => {
      await opened(counts, size);
      for (const share of [0, 0.5, 0.85]) { await scroller(share); await wait(150); await change(); }
      await tab.run(() => { for (const at of [0, 1]) document.querySelectorAll(".triage")[at].querySelector("button").click(); });
      assert.ok(await tab.run(() => document.querySelectorAll(".triage .row.ticket").length) > 5, "two Triages are open");
      for (const share of [0, 0.3, 0.85]) { await scroller(share); await wait(150); await change(); }
    });
  }
}
