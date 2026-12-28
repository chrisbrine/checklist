import assert from "node:assert/strict";
import {test} from "node:test";
import {findBrowser, Tab} from "./testing/browser.js";
import {installDom} from "./testing/fake-dom.js";
import {servePage} from "./testing/take-server.js";
import {packageDirectory} from "./testing/web-core.js";

test("only a matching desktop Overview skips the hidden workspace and project rails", async t => {
  installDom();
  const {host, useHost} = await import("./host.js");
  const {renderRail, ui} = await import("./layout.js");
  const previous = host();
  t.after(() => useHost(previous));
  const workspace = t.mock.method(ui.workspaceNav, "replaceChildren");
  const projects = t.mock.method(ui.projects, "replaceChildren");
  const state = {surface: "overview", projects: [{id: "p", name: "Atlas"}]};
  function paint(kind, surface, chrome = "host") {
    useHost({kind, capabilities: {start: {surface}, chrome}});
    renderRail(state, assert.fail);
  }
  document.documentElement.dataset.chrome = "host";
  paint("desktop", "overview");
  assert.equal(workspace.mock.callCount(), 0);
  assert.equal(projects.mock.callCount(), 0);
  paint("web", "overview");
  paint("desktop", "activity");
  paint("desktop", "overview", "page");
  state.surface = "agents";
  paint("desktop", "overview");
  state.surface = "overview";
  delete document.documentElement.dataset.chrome;
  paint("desktop", "overview");
  assert.equal(workspace.mock.callCount(), 5);
  assert.equal(projects.mock.callCount(), 5);
  assert.match(ui.projects.textContent, /Atlas/);
});

async function decoderStartup() {
  const {loadWebCore} = await import("/read.js");
  const {useHost} = await import("/host.js");
  const {deadlineMilliseconds} = await import("/loader.js");
  const original = window.fetch;
  let requests = 0;
  window.fetch = async (url, options) => {
    if (++requests === 2) throw new Error("Decoder unavailable");
    return original(url, options);
  };
  const select = (kind, surface) => useHost({kind, capabilities: {chrome: "host", start: {surface}}});
  select("desktop", "overview");
  const first = loadWebCore();
  const next = loadWebCore(deadlineMilliseconds);
  const initialized = typeof (await next).decodeWorkspaceOverview;
  const same = first === next;
  const loaded = requests;
  select("desktop", "overview");
  const failed = loadWebCore();
  const early = await failed.catch(error => error.message);
  const later = await loadWebCore(deadlineMilliseconds).catch(error => error.message);
  const afterFailure = requests;
  for (const [kind, surface] of [["desktop", "activity"], ["web", "overview"]]) {
    select(kind, surface);
    await loadWebCore(deadlineMilliseconds);
    await loadWebCore(deadlineMilliseconds);
  }
  return {same, initialized, loaded, early, later, afterFailure, requests, deadlineMilliseconds};
}

test("Overview shares one decoder initialization per desktop host including an early failure", async t => {
  const fixture = await servePage(packageDirectory(), new Map());
  t.after(() => fixture.close());
  const tab = await Tab.open(findBrowser());
  t.after(() => tab.close());
  const url = new URL("/style.css", fixture.origin).href;
  await tab.send("Page.navigate", {url});
  await tab.until("same-origin document", target => location.href === target && document.readyState === "complete", url);
  assert.deepEqual(await tab.run(decoderStartup), {
    same: true, initialized: "function", loaded: 1, early: "Decoder unavailable", later: "Decoder unavailable",
    afterFailure: 2, requests: 6, deadlineMilliseconds: 15000,
  });
});
