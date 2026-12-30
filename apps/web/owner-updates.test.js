import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {host, useHost} from "./host.js";
import {Workspace} from "./live.js";
import {Updates, preferences} from "./owner-updates.js";

function setup() {
  installDom();
  document.querySelectorAll = selector => document.body.querySelectorAll(selector);
  const calls = [];
  const update = {stream: "testing", state: "available", current_version: "1", available_version: "2"};
  let auto = false;
  window.__checklistHost = {
    capabilities: ["host_update_status", "host_update_action"],
    async request(kind, args) {
      const action = args?.action && JSON.parse(args.action);
      calls.push(action ?? args?.place ?? kind);
      if (action?.action === "apply") update.state = update.state === "available" ? "downloading" : "ready_to_restart";
      if (action?.action === "switch_stream") update.stream = action.stream;
      if (args?.place) auto = args.place === "update:auto:on";
      return {update: {...update}, auto_apply: auto};
    },
  };
  const forms = new Map();
  const view = Object.assign(Object.create(Updates.prototype), {
    app: {writes: {forms}}, prefs: preferences(), indicator: document.createElement("button"), lastActivity: performance.now(),
  });
  return {view, forms, update, calls};
}

test("native stream round-trip, check and closed stream vocabulary", async () => {
  const {view, update, calls} = setup();
  for (const stream of ["nightly", "testing"]) {
    await view.sync({action: "switch_stream", stream});
    assert.equal(view.prefs.stream, stream);
  }
  await view.sync({action: "check"});
  assert.equal(calls.at(-1).action, "check");
  assert.match(view.indicator.textContent, /available · 1 · 2/);
  update.stream = "stable";
  await assert.rejects(view.check(), /Unknown update stream/);
});

test("manual update checks for changes again after download and waits for a new click", async () => {
  const {view, forms, update, calls} = setup();
  await view.sync({action: "apply"});
  assert.equal(update.state, "downloading");
  forms.set("ticket", {draft: {text: "keep me"}});
  update.state = "ready_to_restart";
  await view.sync();
  assert.match(view.indicator.textContent, /Finish sending/);
  forms.clear();
  await view.sync();
  assert.equal(calls.filter(a => a.action === "apply").length, 1);
  await view.sync({action: "apply"});
  assert.equal(calls.filter(a => a.action === "apply").length, 2);
  assert.equal(document.body.inert, true);
});

test("idle restart requires opt-in, inactivity, a healthy release and no unsent work", async () => {
  const {view, forms, update} = setup();
  await view.sync();
  assert.equal(view.auto, false);
  await view.sync({action: "auto", enabled: true});
  assert.equal(view.auto, true);
  assert.equal(update.state, "available");
  view.lastActivity -= 301000;
  forms.set("write", {busy: true});
  await view.sync();
  forms.clear();
  update.message = "Retry manually.";
  await view.sync();
  assert.equal(update.state, "available");
  update.available_version = "3";
  update.message = null;
  await view.sync();
  assert.equal(update.state, "downloading");
  assert.match(view.indicator.textContent, /downloading · 1 · 3/);
  update.state = "ready_to_restart";
  view.lastActivity = performance.now();
  await view.sync();
  assert.ok(!view.restarting);
  view.lastActivity -= 301000;
  await view.sync();
  assert.ok(view.restarting);
});

test("browser release remains click-driven and independent of native updates", async () => {
  const {view} = setup();
  delete window.__checklistHost;
  view.release = {look: async () => { view.release.isShown = true; }};
  assert.equal(await view.check({action: "check"}), "Reload available");
  assert.equal(view.restarting, undefined);
});

test("only a successful first main render acknowledges the trial, including an empty list", async t => {
  const previous = host();
  t.after(() => useHost(previous));
  useHost({kind: "desktop"});
  for (const result of ["exception", "failure", "empty", "populated"]) {
    const {view, calls} = setup();
    window.addEventListener = () => {};
    document.hidden = true;
    const events = [];
    let finish;
    const rendered = new Promise(resolve => { finish = resolve; });
    const app = {
      core: {}, cache: {clear() {}, answers: 0}, abort() {}, status() {},
      session: {active: true, bootstrap: async () => ({projects: []})},
      detail: {clear() {}}, owner: {updates: view},
      adopt() { events.push("rail"); },
      main: {async load() {
        events.push("loading");
        await rendered;
        if (result === "exception") throw new Error("first render failed");
        if (result === "failure") return false;
        document.body.textContent = result === "empty" ? "No tickets" : "One ticket";
        return true;
      }},
    };
    const workspace = new Workspace(app);
    try {
      const boot = workspace.bootstrap(false);
      await new Promise(resolve => setImmediate(resolve));
      assert.deepEqual(events, ["rail", "loading"]);
      assert.equal(calls.length, 0);
      finish();
      await boot;
      const ready = calls.filter(call => call === "update:workspace");
      assert.equal(ready.length, ["empty", "populated"].includes(result) ? 1 : 0);
    } finally {
      workspace.stop();
      view.lifetime?.abort();
      clearTimeout(view.timer);
    }
  }
});
