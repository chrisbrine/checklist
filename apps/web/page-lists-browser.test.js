/* Each list of the seven shared pages cannot be read once, on stored real answers of the server (CL-1026): the page opens and follows live changes, says it in the place of that
 * list, keeps all others, and shows the list by itself when it can be read again. */
import assert from "node:assert/strict";
import {describe, test} from "node:test";
import {AnswerServer, browser, places, skip} from "./testing/answer-server.js";
import {Tab, wait} from "./testing/browser.js";

const me = "project-identity", project = "/v1/projects/{project}", media = `${project}/media`;
const failure = /could ?n.t load|could not (?:load|be read)|temporarily unavailable|refused this list|may be out of date|Showing earlier|Not up to date/i;

/** What a page shows from each of its lists, and a change that touches it. Lists of one page stand beside each other, except those of Media review, which need each other. A list
 * that is read `from` another one is not there without it. */
const pages = {
  needs_you: {
    "/v1/workspace?limit&owner_inbox_status&surface": {shows: /Choose paint/, change: ["needs_you", me]},
    "/v1/tickets?filter&limit": {shows: /Your tickets\s+1/, change: ["tickets", me]},
    [`${project}/requests/r?more`]: {shows: /Which colour/, at: "detail", from: "/v1/workspace?limit&owner_inbox_status&surface", change: ["needs_you", me]},
  },
  tickets: {[`${project}/tickets?filter&limit`]: {shows: /Second/, change: ["tickets", me]}},
  overview: {
    "/v1/workspace/overview/summary?limit": {shows: /Owner requests\s+1 total/, change: ["needs_you", me]},
    "/v1/workspace/overview?since&surface overview": {shows: /Ready for pickup/, change: ["tickets", me]},
  },
  agents: {"/v1/agents/roster?limit&view": {shows: /Other Project Worker/, change: ["agents", me]}},
  activity: {"/v1/workspace/activity?limit": {shows: /7 matching/, change: ["tickets", me]}},
  project_info: {
    [`${project}?view`]: {shows: /Keep shared reads/, change: ["projects", "proj-alpha"]},
    [`${project}/policy`]: {shows: /No policy text/, change: ["policy", "proj-alpha"]},
    [`${project}/taxonomy`]: {shows: /Statuses and tags[^]*Queued/, change: ["taxonomy", "proj-alpha"]},
  },
  media: Object.fromEntries([`${media}/types?limit`, `${media}/rounds?limit&state`, `${media}/rounds/r-1`, `${media}/rounds/r-1/items?filter&limit`]
    .map(kind => [kind, {shows: /0 of 1 decided/, isAll: true, change: ["media_review", me]}])),
};

/** The same for what a page reads when something on it is opened. `open` runs in the page. */
const pause = "new Promise(done => setTimeout(done, 400))", detail = `${project}/tickets/ticket-one`;
const opened = {
  "tickets, a ticket": {page: "tickets", open: `async () => {
    if (!document.querySelector("#list [data-key*='ticket-one']")) { for (const node of document.querySelectorAll("#list [aria-expanded=false]")) node.click(); await ${pause}; }
    document.querySelector("#list [data-key*='ticket-one']").click(); }`, lists: {
    [detail]: {shows: /Approve evidence/, change: ["tickets", me], isAll: true},
    [`${detail}/relations?limit`]: {shows: /ID-2 · Second/, change: ["tickets", me]},
  }},
  "agents, a session": {page: "agents", open: `() => document.querySelector("#list [data-key*='sess-working']").click()`, lists: {
    "/v1/agents/sess-working/received?limit&project_id": {shows: /Handoff/, change: ["received", me]},
  }},
  "overview, a group": {page: "overview", at: "main", open: `() => document.querySelector("#list [data-key='needs_pickup']").click()`, lists: {
    "/v1/workspace/overview?limit&surface needs_pickup": {shows: /pickup-new/, at: "main", change: ["tickets", me]},
  }},
  "media, an item": {page: "media", open: `() => [...document.querySelectorAll("#list button")].find(node => node.innerText.trim() === "Details").click()`, lists: {
    [`${media}/rounds/r-1/items/i-1`]: {shows: /Keep ears/, change: ["media_review", me]},
  }},
};
const cases = {...Object.fromEntries(Object.entries(pages).map(([page, lists]) => [page, {page, lists}])), ...opened};
for (const {lists, open} of Object.values(opened)) for (const list of Object.values(lists)) Object.assign(list, {at: list.at ?? "detail", open});

const texts = tab => tab.run(() => Object.fromEntries(["main", "detail"].map(id => [id, document.getElementById(id)?.innerText.replace(/T{20,}/g, "T…").replace(/\s+/g, " ") ?? ""])));

/** Waits for a state of the page that `isRight` accepts, and gives its texts. */
async function until(tab, what, isRight, seconds = 9) {
  let seen;
  for (let tries = 0; tries < seconds * 20; tries += 1) {
    seen = await texts(tab);
    if (await isRight(seen)) return seen;
    await wait(50);
  }
  throw new Error(`Timed out waiting for ${what}. Failures ${JSON.stringify(Object.values(seen).map(text => failure.exec(text)?.[0]))}. The page says: ${JSON.stringify(seen)}`);
}

const visible = (seen, {at = "main", shows}) => shows.test(seen[at]);

async function visit(tab, server, {page, open}) {
  server.asked = [];
  await tab.send("Page.navigate", {url: "about:blank"});
  for (const stream of server.streams) stream.destroy();
  await tab.send("Page.navigate", {url: `${server.address}#${places[page]}`});
  if (!open) return;
  await until(tab, "the page around it", seen => Object.values(pages[page]).every(list => visible(seen, list)) && server.streams.size === 1);
  await tab.run(open);
}

/** Every other list of the page still stands there, and a change of it is read. */
async function checkOthers(tab, server, lists, kind) {
  const {isAll} = lists[kind], others = Object.entries(lists).filter(([one, {from}]) => one !== kind && !isAll && from !== kind);
  const seen = await texts(tab);
  for (const [one, list] of others) assert.ok(visible(seen, list), `${one} is there without ${kind}: ${JSON.stringify(seen)}`);
  for (const [one, {change}] of others) {
    server.asked = [];
    server.change(...change);
    await until(tab, `the change of ${one}`, () => server.asked.includes(one), 3);
  }
}

const isWhole = (lists, before = null) => seen => Object.values(lists).every(list => visible(seen, list) || (before && list.from === before)) && !failure.test(seen.main) && !failure.test(seen.detail);

/** An older server refuses one list for good, and its neighbour breaks once. Nobody presses anything. */
describe("a list that is refused hides no failure of another one", {skip, concurrency: 3}, () => {
  for (const page of ["needs_you", "overview", "project_info"]) {
    test(page, async t => {
      const [[refused], [broken, list]] = Object.entries(pages[page]).filter(([, {at, from}]) => !at && !from), server = await new AnswerServer(page).open(), tab = await Tab.open(browser);
      t.after(async () => { server.close(); await tab.close(); });
      Object.assign(server, {refused: {[refused]: 400}, bad: broken, fault: 503});
      await visit(tab, server, {page});
      await until(tab, "both failures", seen => failure.test(seen.main) && !visible(seen, list) && server.streams.size === 1);
      server.bad = null;
      await until(tab, "the list that broke", seen => visible(seen, list), 15);
    });
  }
});

describe("one list at a time", {skip, concurrency: 4}, () => {
  for (const [name, one] of Object.entries(cases)) {
    const {page, lists} = one;
    describe(`${name}: a list that cannot be read costs only its own part`, {concurrency: 1}, () => {
      let server, tab;
      test("everything can be read", async () => {
        server = await new AnswerServer(page).open();
        tab = await Tab.open(browser);
        await visit(tab, server, one);
        await until(tab, "the whole page", seen => isWhole(lists)(seen) && server.streams.size === 1);
        assert.deepEqual(Object.keys(lists).filter(kind => !server.asked.includes(kind)), [], `asked ${JSON.stringify(server.asked)}`);
      });

      for (const kind of Object.keys(lists)) {
        for (const fault of ["unreadable", 503]) {
          test(`${kind} (${fault}) while the page opens, and then again`, async () => {
            Object.assign(server, {bad: kind, fault});
            await visit(tab, server, one);
            // With a single list that breaks nothing at all can be read, and the page waits for the server as before, without a stream.
            const {at = "main"} = lists[kind], isAway = fault === 503 && !one.open && ["agents", "activity"].includes(page), said = seen => failure.test(seen[at]) && !visible(seen, lists[kind]);
            const seen = await until(tab, "the message of the list", now => said(now) && server.streams.size === (isAway ? 0 : 1));
            if (Object.keys(lists).length > 1 && !lists[kind].isAll) assert.equal(await tab.run(() => document.getElementById("status").textContent), "", `only the list itself says it: ${JSON.stringify(seen)}`);
            await checkOthers(tab, server, lists, kind);
            server.mend();
            await until(tab, "the list by itself", isWhole(lists, kind), 20);
          });
        }

        test(`${kind} on an open page: the old rows stay and say that they are old, whatever draws the page again`, async () => {
          server.bad = null;
          await visit(tab, server, one);
          await until(tab, "the whole page", seen => isWhole(lists)(seen) && server.streams.size === 1);
          Object.assign(server, {bad: kind, fault: "unreadable"});
          const {at = "main", change} = lists[kind];
          server.change(...change);
          await until(tab, "the message of the list", seen => failure.test(seen[at]), 4);
          await tab.run(() => { window.dispatchEvent(new Event("resize")); for (const node of document.querySelectorAll("[aria-expanded]")) if (node.closest("#list")) { node.click(); node.click(); } });
          await wait(300);
          assert.match((await texts(tab))[at], failure);
          await checkOthers(tab, server, lists, kind);
          server.mend(); // The quick tries can be over on a slow machine.
          await until(tab, "the list by itself", isWhole(lists), 20);
        });
      }

      test("the browser reported no error", async () => {
        const {problems} = tab;
        await tab.close();
        server.close();
        assert.deepEqual(problems, []);
      });
    });
  }
});
