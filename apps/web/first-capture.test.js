import assert from "node:assert/strict";
import {test} from "node:test";
import {openPage, project, skip} from "./testing/owner-browser.js";
import {projectSelector} from "./routes.js";

const fresh = "abbafeed-1111-4111-8111-111111111111";
const grant = {id: fresh, selector: projectSelector(fresh), name: "Studio", tickets_readable: true, writable_actions: ["*"]};

async function journey(t, chrome) {
  const session = await openPage(t, "overview", chrome);
  const {tab} = session;
  if (!chrome) await tab.send("Emulation.setDeviceMetricsOverride", {width: 360, height: 740, deviceScaleFactor: 1, mobile: false});
  await tab.run(() => {
    window.prompts = 0;
    window.confirm = () => { prompts++; return false; };
  });
  const actions = [], typed = [];
  async function press(label) {
    await tab.until(label, text => {
      const root = document.querySelector("dialog[open]") ?? document.querySelector(".workspace-overview");
      const control = [...root?.querySelectorAll("button") ?? []].find(node =>
        node.textContent === text && !node.matches(":disabled") && node.getClientRects().length);
      if (!control) return false;
      control.scrollIntoView({block: "center"});
      control.click();
      return true;
    }, label);
    actions.push(label);
  }
  async function type(name, text) {
    await tab.until(name, key => document.activeElement?.name === key, name);
    await tab.send("Input.insertText", {text});
    typed.push(name);
  }
  async function saved() {
    await tab.until("confirmed", () => !document.querySelector("dialog[open]"));
    assert.equal(await tab.run(() => prompts), 0);
    assert.deepEqual(tab.problems, []);
  }
  return {...session, actions, typed, press, type, saved};
}

function setup(session, allow = true) {
  const {server, media} = session;
  media.page = () => ({rows: []});
  media.command = (method, args) => {
    if (method === "project_create") {
      if (allow) server.projects.push(grant);
      return {id: fresh, name: args.name, revision: 1};
    }
    return {id: method === "epic_create" ? "general" : "first", project_id: fresh, revision: 1, ...args};
  };
}

for (const chrome of [undefined, "app"]) {
  test("admitted " + (chrome ?? "narrow browser") + " creates a project and first draft in five activations", {skip}, async t => {
    const j = await journey(t, chrome);
    setup(j);
    await j.press("New project");
    await j.type("name", "Studio");
    await j.press("New project");
    await j.tab.until("next action focused", () => document.activeElement?.textContent === "Add first ticket");
    await j.press("Add first ticket");
    await j.type("title", "First idea");
    await j.press("Create General Epic");
    await j.tab.until("title focus restored", () => document.activeElement?.name === "title" &&
      document.querySelector("dialog form").elements.epic_id.value === "general");
    await j.press("New ticket");
    await j.saved();
    assert.equal(j.actions.length, 5);
    assert.deepEqual(j.typed, ["name", "title"]);
    assert.deepEqual(j.sent.map(row => row.url.split("/").at(-1)), ["project_create", "epic_create", "task_create"]);
    assert.deepEqual(j.sent[0].args, {name: "Studio"});
    assert.deepEqual(j.sent[1].args, {name: "General"});
    assert.deepEqual(j.sent.slice(1).map(row => row.project_id), [fresh, fresh]);
    assert.equal(j.sent[2].args.epic_id, "general");
    assert.equal(j.sent[2].args.readiness, "draft");
    assert.equal(j.sent[2].args.title, "First idea");
  });
}

test("late project access never substitutes another writable project or repeats creation", {skip}, async t => {
  const j = await journey(t);
  setup(j, false);
  await j.press("New project");
  await j.type("name", "Studio");
  await j.press("New project");
  await j.tab.until("access pending", () => document.querySelector("dialog")?.innerText.includes("Refresh access"));
  assert.equal(await j.tab.run(() => document.querySelector("dialog").innerText.includes("Add first ticket")), false);
  j.server.projects.push(grant);
  await j.press("Refresh access");
  await j.press("Add first ticket");
  assert.equal(await j.tab.run(() => document.querySelector("dialog[open] form").elements.project.value), fresh);
  assert.equal(j.sent.length, 1);
});

async function selected(j) {
  await j.tab.until("project", id => {
    const choice = document.querySelector('.workspace-overview select[aria-label="Project"]');
    if (!choice) return false;
    choice.value = id;
    choice.dispatchEvent(new Event("change"));
    return true;
  }, project);
  j.media.page = () => ({rows: [
    {project_id: project, id: "past", title: "Archived", archived: true},
    {project_id: "other", id: "other", title: "Foreign"},
    ...["one", "two"].map(id => ({project_id: project, title: id, id, archived: false})),
  ]});
  await j.press("New ticket");
  await j.tab.until("real default", () => document.querySelector("dialog form")?.elements.epic_id.value === "one");
  await j.type("title", "Reopen a file");
}

test("selected project takes a title alone, or five presses with an explicit Epic and Bug", {skip}, async t => {
  const j = await journey(t);
  await selected(j);
  await j.press("New ticket");
  await j.saved();
  assert.equal(j.sent[0].args.epic_id, "one");
  assert.equal(j.sent[0].args.readiness, "draft");
  assert.deepEqual(j.typed, ["title"]);
  j.actions.length = 0;
  await selected(j);
  await j.tab.run(() => {
    const picker = document.querySelector('[aria-label="Choose an Epic"]');
    picker.value = "two";
    picker.dispatchEvent(new Event("change", {bubbles: true}));
  });
  j.actions.push("Open Epic list", "Choose Epic");
  await j.press("Report a bug");
  await j.press("New ticket");
  await j.saved();
  assert.equal(j.actions.length, 5);
  assert.equal(j.sent[1].args.epic_id, "two");
  assert.equal(j.sent[1].args.kind, "bug");
});

for (const reopen of [false, true]) test("lost project, Epic and ticket receipts reconcile once " +
  (reopen ? "after dismissal" : "in the open form"), {skip}, async t => {
  const j = await journey(t);
  setup(j);
  await j.tab.run(() => {
    const send = window.fetch.bind(window), recorded = new Map();
    window.replays = [];
    window.fetch = async (path, init) => {
      if (!String(path).includes("/commands/")) return send(path, init);
      const id = JSON.parse(init.body).command_id;
      if (recorded.has(id)) {
        const previous = recorded.get(id);
        replays.push(previous.path === path && previous.body === init.body);
        return previous.response;
      }
      const response = await send(path, init);
      recorded.set(id, {response, path, body: init.body});
      throw new TypeError("Lost reply");
    };
  });
  await j.press("New project");
  await j.type("name", "Studio");
  await j.press("New project");
  if (reopen) {
    await j.tab.until("project retry", () => document.querySelector("dialog").innerText.includes("Retry exact request"));
    await escape(j.tab);
    await j.press("New project");
  }
  await j.press("Retry exact request");
  await j.press("Add first ticket");
  await j.type("title", "Retain this");
  await j.press("Create General Epic");
  if (reopen) {
    await j.tab.until("Epic retry", () => document.querySelector("dialog").innerText.includes("Retry creating Epic"));
    await escape(j.tab);
    await j.press("New ticket");
    assert.equal(await title(j.tab), "Retain this");
  }
  await j.press("Retry creating Epic");
  await j.press("New ticket");
  await j.tab.until("locked draft", () => document.querySelector("dialog form fieldset")?.disabled);
  assert.equal(await j.tab.run(() => document.querySelector("dialog form").elements.title.value), "Retain this");
  if (reopen) {
    await j.press("Finish later");
    await j.press("New ticket");
  }
  await j.press("Retry exact request");
  await j.saved();
  assert.deepEqual(await j.tab.run(() => replays), [true, true, true]);
  assert.equal(j.sent.length, 3);
  assert.equal(j.sent[2].args.title, "Retain this");
});

test("slow defaults cannot submit a disabled Bug or lose the title", {skip}, async t => {
  const j = await journey(t);
  await j.tab.run(id => {
    const original = window.fetch;
    window.fetch = (path, init) => String(path).endsWith("/settings")
      ? new Promise(resolve => {
        window.defaultsReady = () => resolve(Response.json({data: {id, capture_defaults: {
          enabled_kinds: ["work"], default_kind: "work",
        }}}));
      }) : original(path, init);
  }, project);
  await selected(j);
  await j.press("Report a bug");
  await j.press("New ticket");
  await j.tab.run(() => window.defaultsReady());
  await j.tab.until("review changed kind", () => document.activeElement?.getAttribute("role") === "alert");
  assert.deepEqual(await j.tab.run(() => {
    const form = document.querySelector("dialog form");
    return [form.elements.title.value, form.querySelector(".capture-bug").hidden, form.elements.kind.value];
  }), ["Reopen a file", true, ""]);
  assert.equal(j.sent.length, 0);
});

async function escape(tab) {
  for (const type of ["keyDown", "keyUp"]) {
    await tab.send("Input.dispatchKeyEvent", {type, key: "Escape", windowsVirtualKeyCode: 27});
  }
  await tab.until("dialog dismissed", () => !document.querySelector("dialog[open]"));
}

const title = tab => tab.run(() => document.querySelector("dialog[open] form").elements.title.value);

test("a lost ticket reply survives Escape and reopen without a second create", {skip}, async t => {
  const j = await journey(t);
  await selected(j);
  await j.tab.run(() => {
    const send = window.fetch.bind(window);
    window.fetch = async (path, init) => {
      if (!String(path).endsWith("/task_create")) return send(path, init);
      if (window.original) {
        window.exact = original === init.body;
        if (exact) return window.receipt;
        return send(path, init);
      }
      window.original = init.body;
      window.receipt = await send(path, init);
      throw new TypeError("Lost reply");
    };
  });
  await j.press("New ticket");
  await j.tab.until("unconfirmed ticket", () => document.querySelector("dialog").innerText.includes("Retry exact request"));
  await escape(j.tab);
  await j.press("New ticket");
  assert.equal(await title(j.tab), "Reopen a file");
  await j.tab.run(() => document.querySelector("dialog[open] form").requestSubmit());
  await j.saved();
  assert.equal(j.sent.length, 1);
  assert.equal(await j.tab.run(() => window.exact), true);
});

test("project creation refresh keeps the original project draft separate", {skip}, async t => {
  const j = await journey(t);
  await selected(j);
  await escape(j.tab);
  await j.press("New ticket");
  assert.equal(await title(j.tab), "Reopen a file");
  await escape(j.tab);
  setup(j);
  await j.press("New project");
  await j.type("name", "Studio");
  await j.press("New project");
  await j.tab.until("access", () => document.activeElement?.textContent === "Add first ticket");
  await escape(j.tab);
  await j.press("New ticket");
  assert.equal(await j.tab.run(() => document.querySelector("dialog[open] form").elements.project.value), project);
  assert.equal(await title(j.tab), "Reopen a file");
  assert.equal(j.sent.length, 1);
});

test("a saved draft in the new project does not replace the first project's draft", {skip}, async t => {
  const j = await journey(t);
  await selected(j);
  await escape(j.tab);
  setup(j);
  await j.press("New project");
  await j.type("name", "Studio");
  await j.press("New project");
  await j.press("Add first ticket");
  assert.equal(await title(j.tab), "");
  await j.type("title", "Only for Studio");
  await escape(j.tab);
  await j.press("New ticket");
  assert.equal(await title(j.tab), "Reopen a file");
  await escape(j.tab);
  await j.tab.run(id => {
    const picker = document.querySelector(".workspace-overview select");
    picker.value = id;
    picker.dispatchEvent(new Event("change"));
  }, fresh);
  await j.press("New ticket");
  assert.equal(await title(j.tab), "Only for Studio");
  assert.equal(j.sent.length, 1);
});

test("revoking and restoring project access does not restore private drafts", {skip}, async t => {
  const j = await journey(t);
  await selected(j);
  await escape(j.tab);
  setup(j);
  const original = j.server.projects.find(row => row.id === project);
  original.writable_actions = [];
  await j.press("New project");
  await j.type("name", "Studio");
  await j.press("New project");
  await j.tab.until("access changed", () => !document.querySelector("dialog[open]"));
  original.writable_actions = ["*"];
  j.media.command = () => ({id: fresh, name: "Studio", revision: 2});
  await j.press("New project");
  await j.type("name", "Other");
  await j.press("New project");
  await j.tab.until("access restored", () => !document.querySelector("dialog[open]"));
  await j.press("New ticket");
  assert.equal(await j.tab.run(() => document.querySelector("dialog[open] form").elements.project.value), project);
  assert.equal(await title(j.tab), "");
});
