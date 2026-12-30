import assert from "node:assert/strict";
import {execFileSync} from "node:child_process";
import {createHash} from "node:crypto";
import {afterEach, test} from "node:test";
import {createHost, useHost} from "./host.js";
import {OwnerActions} from "./owner-actions.js";
import {createBackup, currentProject, portable} from "./owner-export.js";
import {storageForms} from "./owner-storage-actions.js";
import {projectSelector} from "./routes.js";
import {installDom} from "./testing/fake-dom.js";

const project = "p";
const backup_id = "11111111-2222-4333-8444-555555555555";
const export_id = "11111111-2222-4333-8444-555555555556";
const manifest_id = "11111111-2222-4333-8444-555555555557";
const id = "11111111-2222-4333-8444-555555555558";
const payload = JSON.stringify({type: "tickets", rows: []});
const hash = bytes => createHash("sha256").update(bytes).digest();
const part = {id, bytes: payload.length, sha256: [...hash(payload)]};
const backup = {backup_id, manifest_sha256: "f".repeat(64), verified_at: "2026-12-29", status: "complete"};
afterEach(() => useHost(null));

test("export retains its download link and registers the same link and blob when a desktop hook exists", t => {
  installDom();
  const view = {dialog: new EventTarget(), body: document.body};
  const file = {name: "project.json", data: new Blob([payload])};
  const {present} = storageForms(project).find(form => form.method === "export_project");
  t.after(() => {
    view.dialog.dispatchEvent(new Event("close"));
    delete globalThis.checklistDesktopExport;
  });
  present(view, file);
  assert.equal(view.body.firstChild.getAttribute("download"), file.name);
  assert.match(view.body.firstChild.getAttribute("href"), /^blob:/);
  const saved = new WeakMap();
  globalThis.checklistDesktopExport = (link, data) => saved.set(link, data);
  present(view, file);
  assert.equal(saved.get(view.body.firstChild), file.data);
});

function setup(overrides = {}, data = payload) {
  const manifest = {format: "portable_export", version: 1, project_id: project, export_id, parts: [part], ...overrides};
  const index = JSON.stringify(manifest);
  const result = {export_id, manifest_id, part_count: manifest.parts.length, manifest_sha256: hash(index).toString("hex")};
  const calls = [];
  useHost(Object.assign(createHost(), {fetch(path) {
    calls.push(path);
    if (path === "/v1/backups/" + backup_id) return Response.json({data: backup});
    const base = "/v1/projects/" + projectSelector(project) + "/exports/" + export_id + "/parts/";
    const query = "?manifest_sha256=" + result.manifest_sha256;
    if (path === base + manifest_id + query) return new Response(index);
    assert.equal(path, base + id + query);
    return new Response(data);
  }}));
  const work = new OwnerActions({state: {projects: [{id: project, writable_actions: ["*"]}]},
    run: (lane, fn) => lane.run(fn)}, "export");
  work.send = (method, scope, args, params) => {
    assert.deepEqual([method, scope, args, params], ["backup_export", project, {format_version: 1}, {backup_id}]);
    return {result};
  };
  return {work, calls, result, index};
}

test("verified portable archive preserves the original manifest and every part byte", async () => {
  const {work, calls, index} = setup();
  const file = await portable(work, {backup_id}, project);
  const input = Buffer.from(await file.data.arrayBuffer());
  assert.equal(file.name, "Checklist-export-" + export_id + ".tar");
  assert.equal(calls.length, 3);
  for (const [name, value] of [["manifest.json", index], [id + ".json", payload]]) {
    assert.equal(execFileSync("tar", ["-xOf", "-", name], {input, encoding: "utf8"}), value);
  }
});

test("portable downloads reject changed manifests, foreign scopes, ambiguous parts and incorrect bytes", async () => {
  const {work, result} = setup();
  result.manifest_sha256 = "a".repeat(64);
  await assert.rejects(portable(work, {backup_id}, project));
  for (const config of [{project_id: "other"}, {export_id: "other"}, {parts: [part, part]},
    {parts: [{...part, id: manifest_id}]}, {parts: [{...part, bytes: 999}]}, {version: 2}]) {
    await assert.rejects(portable(setup(config).work, {backup_id}, project));
  }
  await assert.rejects(portable(setup({}, "wrong").work, {backup_id}, project));
  await assert.rejects(portable(work, {backup_id: "../other"}, project));
});

test("server backup receipt is verified independently and project JSON must match the requested scope", async () => {
  const {work} = setup();
  work.send = () => ({result: backup});
  assert.deepEqual(await createBackup(work), backup);
  work.send = () => ({result: {...backup, manifest_sha256: "a".repeat(64)}});
  await assert.rejects(createBackup(work));
  work.send = () => ({result: {project: {id: project}}});
  assert.deepEqual(JSON.parse(await (await currentProject(work, {}, project)).data.text()), {project: {id: project}});
  await assert.rejects(currentProject(work, {}, "other"));
});
