/* A page in the Mac app loses one of its projects (CL-1026). The app hides the page and shows it again when the page follows live changes and has said that it forgot the project.
 * The first reads after the loss can fail or take long, so everything of that project has to be gone before them. The answers are the stored real ones of the server, and a
 * script stands in for the app. */
import assert from "node:assert/strict";
import {after, describe, test} from "node:test";
import {projectSelector} from "./routes.js";
import {AnswerServer, browser, places, projects, skip} from "./testing/answer-server.js";
import {Tab, wait} from "./testing/browser.js";

/** Starts the page as the app does. `trail` keeps what the page holds of the lost project at each word to the app: its rows, controls, pictures and dialogs. */
const entry = `import {useHost} from "./host.js";
window.trail = [];
let stream = null;
const holds = () => (window.lost ?? []).filter(name => document.documentElement.outerHTML.includes(name));
window.push = text => stream?.enqueue(new TextEncoder().encode(text));
const host = useHost({
  kind: "desktop", openSession: async () => null,
  forgot: after => { trail.push({word: "forgot", after, holds: holds()}); },
  async fetch(path, {signal, headers = {}} = {}) {
    signal?.throwIfAborted();
    if (path !== "/v1/events") return fetch(path, {signal, headers});
    const body = new ReadableStream({start: controller => { stream = controller; }, cancel: () => { stream = null; }});
    trail.push({word: "follows", after: headers["Last-Event-ID"], holds: holds()});
    push("event: ready\\nid: " + headers["Last-Event-ID"] + "\\ndata: {}\\n\\n");
    return new Response(body, {headers: {"Content-Type": "text/event-stream"}});
  },
});
host.capabilities = Object.freeze({chrome: "host", actions: [], start: {}, requests: [], capabilities: []});
Object.freeze(host);
await import("./main.js?page");`;

const me = "project-identity";
const press = selector => `() => document.querySelector(${JSON.stringify(selector)}).click()`;
const ticket = `async () => {
  for (const node of document.querySelectorAll("#list [aria-expanded=false]")) node.click();
  await new Promise(done => setTimeout(done, 400));
  document.querySelector("#list [data-key*='ticket-one']").click(); }`;

/** Every shared page that can show more than one project, or can lose the one that it shows. `steps` open something of the project that leaves. */
const cases = {
  "All Tickets": {answers: "tickets", place: "surface=all", shows: /Second/},
  "All Tickets with an open ticket": {answers: "tickets", place: "surface=all", shows: /Second/, returns: /Private/, steps: [[ticket, /No acceptance criteria/]]},
  "the tickets of the project itself, with an open ticket": {answers: "tickets", shows: /Second/, returns: /Private/, steps: [[ticket, /No acceptance criteria/]]},
  "Needs You with an open request": {answers: "needs_you", shows: /Which colour/, returns: /Choose paint/},
  "Overview with a request": {answers: "overview", shows: /Owner requests\s+1 total/},
  "Overview with an open group": {answers: "overview", shows: /Owner requests\s+1 total/, steps: [[press("#list [data-key='needs_pickup']"), /pickup-new/]]},
  "Agents with an open session": {answers: "agents", shows: /Other Project Worker/, steps: [[press("#list [data-key*='sess-working']"), /Handoff/]]},
  "Activity": {answers: "activity", shows: /7 matching/},
  "Project info": {answers: "project_info", shows: /Keep shared reads/, returns: /Project proj-alpha/, project: "proj-alpha"},
  "Media review with an open item": {answers: "media", shows: /0 of 1 decided/, returns: /Project project-identity/, steps: [[`() => [...document.querySelectorAll("#list button")].find(node => node.innerText.trim() === "Details").click()`, /Keep ears/]]},
};
/** What the first reads after the loss meet. In the last case the answers are still those from before, with rows of the project. */
const faults = {"the server is away": 503, "no answer can be read": "unreadable", "nothing answers": "hangs", "the answers still name the project": null};
const text = () => document.body?.innerText ?? "";

async function open(tab, server, {place, shows, steps = [], project = me}) {
  Object.assign(server, {bad: null, projects});
  await tab.send("Page.navigate", {url: "about:blank"});
  await tab.send("Page.navigate", {url: `${server.address}#${place ?? places[server.name]}`});
  await tab.until("the page", () => window.trail?.at(-1)?.word === "follows");
  const shown = async pattern => {
    for (let tries = 0; tries < 160; tries += 1) { if (pattern.test(await tab.run(text))) return; await wait(50); }
    assert.fail(`${pattern} is not shown: ${(await tab.run(text)).replace(/\s+/g, " ").slice(0, 600)}`);
  };
  await shown(shows);
  for (const [step, pattern] of steps) { await tab.run(step); await shown(pattern); }
  const names = [project, projectSelector(project)];
  assert.equal(await tab.run(names => { window.lost = names; window.trail = []; return document.documentElement.outerHTML.includes(names[0]); }, names), true, "the page holds something of the project");
  return shown;
}

const lose = (tab, server, project = me) => { server.projects = projects.filter(({id}) => id !== project); return tab.run(() => window.push("event: reset\nid: c1\n\n")); };

describe("a project that leaves is gone before the app shows the page again", {skip, concurrency: 5}, () => {
  for (const [name, one] of Object.entries(cases)) {
    describe(name, {concurrency: 1}, () => {
      let server, tab;
      after(async () => { server?.close(); await tab?.close(); });
      for (const [fault, bad] of Object.entries(faults)) {
        test(fault, async () => {
          server ??= Object.assign(await new AnswerServer(one.answers).open(), {entry});
          tab ??= await Tab.open(browser);
          await open(tab, server, one);
          if (bad) Object.assign(server, {bad: "*", fault: bad});
          await lose(tab, server, one.project);
          await tab.until("the page follows again", () => window.trail.some(({word}) => word === "follows"));
          const trail = await tab.run(() => window.trail);
          assert.deepEqual(trail.slice(0, 2), [{word: "forgot", after: "c1", holds: []}, {word: "follows", after: "c1", holds: []}]);
          await wait(1200); // The first tries again, with their messages.
          assert.deepEqual(await tab.run(() => window.lost.filter(id => document.documentElement.outerHTML.includes(id))), [], "nothing comes back");
        });
      }

      test("with its project the page is whole again", async () => {
        Object.assign(server, {bad: null, projects});
        await open(tab, server, one);
        await lose(tab, server, one.project);
        await tab.until("the page follows again", () => window.trail.some(({word}) => word === "follows"));
        server.projects = projects;
        await tab.run(() => { window.trail = []; window.push("event: reset\nid: c1\n\n"); });
        await tab.until("the page is there", () => window.trail.some(({word}) => word === "follows") && !/could ?n.t load|unavailable|\bLoading/i.test(document.body.innerText));
        assert.deepEqual(tab.problems, []);
      });
    });
  }
});

/** A browser tab hears of it as a change of the projects, without a new start. It is in sight the whole time. */
describe("a project that leaves an open browser tab is gone at once", {skip, concurrency: 5}, () => {
  for (const name of ["All Tickets with an open ticket", "the tickets of the project itself, with an open ticket", "Needs You with an open request", "Agents with an open session", "Activity", "Overview with a request", "Project info", "Media review with an open item"]) {
    test(name, async t => {
      const one = cases[name], {project = me} = one, server = await new AnswerServer(one.answers).open(), tab = await Tab.open(browser);
      t.after(async () => { server.close(); await tab.close(); });
      await tab.send("Page.navigate", {url: `${server.address}#${one.place ?? places[one.answers]}`});
      const shown = pattern => tab.until(`${pattern}`, (source, flags) => new RegExp(source, flags).test(document.body?.innerText), pattern.source, pattern.flags);
      await shown(one.shows);
      for (const [step, pattern] of one.steps ?? []) { await tab.run(step); await shown(pattern); }
      while (!server.streams.size) await wait(20);
      // The new projects can be read, and nothing else.
      Object.assign(server, {projects: projects.filter(({id}) => id !== project), bad: "*", fault: 503});
      server.change("projects", project);
      await tab.until("nothing of the project", names => !names.some(one => document.documentElement.outerHTML.includes(one)), [project, projectSelector(project)]);
      // The project comes back, and the page reads what it shows then by itself. The page of the project itself has given way to All Tickets.
      Object.assign(server, {projects, bad: null});
      server.change("projects", project);
      await shown(one.returns ?? one.shows);
      assert.deepEqual(tab.problems, []);
    });
  }
});
