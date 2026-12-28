import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {AccessRequired} from "./read.js";
import {paths, projectSelector} from "./routes.js";

const project = "alpine";

async function projectApp(t) {
  installDom();
  const {App} = await import("./app.js");
  const selector = projectSelector(project);
  const {host, useHost} = await import("./host.js");
  const before = host();
  t.after(() => {
    delete window.location;
    delete window.__checklistPage;
    delete window.__checklistHost;
    useHost(before);
  });
  return {App, selector, useHost};
}

test("desktop Info skips the hidden rail and Media count but keeps both icons and the 400 fallback", async t => {
  const {App, selector, useHost} = await projectApp(t);
  const {ui} = await import("./layout.js");
  const {ReadRefused} = await import("./read.js");
  const {offerPage} = await import("./media-host.js");
  const start = {project, tab: "info"};
  const capabilities = {start, chrome: "host"};
  useHost({kind: "desktop", capabilities});
  window.location = {hash: "#" + new URLSearchParams(start)};
  window.__checklistHost = {version: 1, capabilities: ["chrome", "open_project", "native_sheet"], request() {}};
  offerPage(window, {});
  const rail = t.mock.method(ui.projects, "replaceChildren");
  const app = new App({decodeWorkspaceOverview() {}}, assert.fail);
  t.after(() => app.abort());
  const reads = [];
  let legacy = false;
  app.reader.json = async (path, decoder, scope, signal) => {
    reads.push(path);
    assert.deepEqual(scope, {project_id: project});
    signal.throwIfAborted();
    if (legacy && path === paths.projectInfo(project)) throw new ReadRefused(400);
    const item = decoder === "decodeProjectDetail" ? {id: project, selector, name: "Atlas", revision: "3",
      archived: false, brief: "A pocket guide", pinned_decisions: []} :
      {project_id: project, revision: "2", rules: [], roles: [], allowed_providers: [], statuses: [], tags: []};
    const icon = {object_id: "art", sha256: "a".repeat(64), version: "4"};
    return {data: {item: decoder === "decodeProjectDetail" ? {...item, icon} : item}};
  };
  const expected = [paths.projectInfo(project), paths.policy(project), paths.taxonomy(project)];
  app.adopt([{id: project, name: "Seed", selector}], false);
  assert.equal(await app.main.load("initial"), true);
  assert.deepEqual(reads, [paths.project(project), ...expected]);
  assert.equal(rail.mock.callCount(), 0);
  for (const node of [ui.headingIcon, ui.list]) {
    assert.match(node.querySelector("img").getAttribute("src"), /art[?]object_version=4&sha256=a{64}$/);
  }
  assert.deepEqual(app.reviewPaths(), []);
  assert.match(ui.list.textContent, /pocket guide/);
  assert.match(ui.list.textContent, /Project settings/);
  reads.length = 0;
  legacy = true;
  assert.equal(await app.main.load("passive"), true);
  assert.deepEqual(reads, [...expected, paths.project(project)]);
  assert.match(ui.list.textContent, /pocket guide/);
  let pending;
  app.reader.json = async (_path, decoder, _scope, signal) => {
    if (decoder === "decodeProjectDetail") throw new AccessRequired();
    pending = signal;
    return new Promise(() => {});
  };
  await app.main.load("passive");
  assert.ok(pending.aborted);
  assert.equal(ui.headingIcon.childNodes.length, 0);
  assert.equal(ui.list.textContent, "");
});

test("browser and other desktop project headers still read the icon and review count", async t => {
  const {App, selector, useHost} = await projectApp(t);
  document.documentElement.dataset.chrome = "host";
  for (const [kind, tab, opening] of [["web", "info", project], ["desktop", "tickets", project], ["desktop", "info", "other"]]) {
    useHost({kind, capabilities: {chrome: "host", start: {project: opening, tab: "info"}}});
    const app = new App({}, assert.fail);
    const reads = [];
    app.loadIcon = id => reads.push(id);
    app.loadReviews = async () => { reads.push("count"); };
    window.location = {hash: "#" + new URLSearchParams({project, tab})};
    app.adopt([{id: project, name: "Atlas", selector}], false);
    assert.deepEqual(reads, [project, "count"]);
    assert.deepEqual(app.reviewPaths(), [paths.mediaReviews(project, null)]);
    app.abort();
  }
});
