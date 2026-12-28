import assert from "node:assert/strict";
import {test} from "node:test";
import {setImmediate} from "node:timers/promises";
import {installDom} from "./testing/fake-dom.js";
import {workspaceOverview} from "./workspace-overview.js";
import {overviewRows} from "./workspace-overview-model.js";

installDom();

const row = (id, ticket_count = "0") => ({id, project_id: id, ticket_count});
const page = rows => ({rows, total: "21", has_more: rows.length < 21,
  next_cursor: rows.length < 21 ? "more" : null, previous_cursor: null});
const combined = rows => ({schema_version: 1, workspace_version: 1, surface: "overview",
  groups: {project_counts: page(rows)}});
const summary = {schema_version: 1, tickets_page: {requests_available: false, tickets_available: true,
  tasks: [], matched_count: "0", has_more: false, next_cursor: null}};

function fixture(fifthName) {
  const projects = Array.from({length: 21}, (_, i) => ({
    id: "p" + String(i + 1).padStart(2, "0"), name: "Folder " + (i + 1),
  }));
  projects[4].name = fifthName;
  projects[5].name = "Folder 5";
  const ranked = projects.map(({id}, i) => row(id, i === 0 ? "1" : "0"));
  // Storage puts p06 ahead of p05, while the bootstrap roster puts p05 first.
  [ranked[4], ranked[5]] = [ranked[5], ranked[4]];
  return {projects, ranked};
}

const click = button => button.listeners.get("click")[0]();

for (const name of ["Folder 5", "Folder 05", "Earlier cached name"]) {
  test("Overview and Show all open the same fifth project when p05 is named " + name, async t => {
    const {projects, ranked} = fixture(name);
    const opened = [], focused = [];
    async function read(query) {
      if (query.surface === "summary") return summary;
      if (query.surface === "overview") return combined(ranked.slice(0, 20));
      focused.push(query);
      return {workspace_version: 1, surface: "project_counts", ...page(ranked)};
    }
    const root = document.createElement("main");
    const view = workspaceOverview(root, {read, projects, openProject: id => opened.push(id)});
    t.after(() => view.dispose());
    assert.equal(await view.ready, true);
    const links = () => root.querySelectorAll("li button");
    assert.equal(links().length, 5);
    for (const link of links()) click(link);
    assert.deepEqual(opened, ["p01", "p02", "p03", "p04", "p06"]);
    assert.equal(links()[4].querySelector(".ov-title").textContent, "Folder 5");
    assert.equal(links()[4].querySelector(".ov-number").textContent, "0");
    click(root.querySelectorAll("button").find(button => button.textContent === "Show all 21"));
    await setImmediate();
    assert.deepEqual(focused, [{surface: "project_counts", limit: 50, cursor: null}]);
    assert.equal(links().length, 21);
    click(links()[4]);
    click(links()[5]);
    assert.deepEqual(opened.slice(5), ["p06", "p05"]);
  });
}

test("Overview validates hidden rows and keeps server ties when correcting out-of-order counts", () => {
  const {projects, ranked} = fixture("Folder 05");
  const scope = new Map(projects.map((project, order) => [project.id, {...project, order}]));
  const rows = ranked.slice(0, 20);
  for (const invalid of [row("unknown"), rows[0], row("p05", "01"), {...rows[5], id: "p06"}]) {
    assert.throws(() => overviewRows(combined(rows.with(5, invalid)), scope));
  }
  rows[19] = row("p20", "9007199254740993");
  rows[0] = row("p01", "9007199254740992");
  [rows[3], rows[4]] = [rows[4], rows[3]];
  const result = overviewRows(combined(rows), scope);
  assert.deepEqual(result.projects.map(r => r.id), ["p20", "p01", "p02", "p03", "p06"]);
  assert.equal(rows.at(-1).id, "p20");
});
