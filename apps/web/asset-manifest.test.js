import {strict as assert} from "node:assert";
import {createHash} from "node:crypto";
import {spawnSync} from "node:child_process";
import {mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync, symlinkSync, writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {join} from "node:path";
import {test} from "node:test";
import {fileURLToPath} from "node:url";
import {servePage} from "./testing/take-server.js";

const script = fileURLToPath(new URL("asset_manifest.py", import.meta.url));
const runner = fileURLToPath(new URL("testing/every-test.js", import.meta.url));
const build = (...args) => spawnSync("python3", ["-B", script, ...args], {encoding: "utf8"});
const name = "asset-manifest.json";

function fixture() {
  const root = mkdtempSync(join(tmpdir(), "web-release-"));
  const source = join(root, "apps", "web"), staging = join(root, "staging");
  mkdirSync(source, {recursive: true});
  mkdirSync(staging);
  for (const file of ["index.html", "main.js", "manifest.webmanifest", "style.css", "future.js", "other.test.js"]) {
    writeFileSync(join(source, file), file);
  }
  for (const file of ["checklist_web_core.js", "checklist_web_core_bg.wasm"]) writeFileSync(join(staging, file), file);
  return {source, staging, publish: () => build("--package", source, staging, root)};
}

function release() {
  const {source, publish} = fixture();
  const run = publish();
  assert.equal(run.status, 0, run.stderr);
  const folder = run.stdout.trim();
  const path = join(folder, name);
  return {folder, path, source, manifest: JSON.parse(readFileSync(path))};
}

test("a release with the take canvas must include its shared player", () => {
  const incomplete = fixture();
  writeFileSync(join(incomplete.source, "take-canvas.js"), "canvas");
  const refused = incomplete.publish();
  assert.equal(refused.status, 2);
  assert.match(refused.stderr, /missing .*webcodecs-player\.js/);

  const complete = fixture();
  const shared = join(complete.source, "../../server/crates/checklist-web-core/js");
  mkdirSync(shared, {recursive: true});
  writeFileSync(join(shared, "webcodecs-player.js"), "player");
  writeFileSync(join(complete.source, "take-canvas.js"), "canvas");
  const run = complete.publish();
  assert.equal(run.status, 0, run.stderr);
  const folder = run.stdout.trim();
  assert.equal(readFileSync(join(folder, "webcodecs-player.js"), "utf8"), "player");
  assert.equal(build("--verify", folder, "--source", complete.source).status, 0);
});

test("a new module joins the closed release without changing any inventory", () => {
  const {folder, manifest} = release();
  assert.deepEqual(Object.keys(manifest).sort(), ["files", "schema_version"]);
  assert.equal(manifest.schema_version, 1);
  assert.deepEqual(manifest.files.map(item => item.path), ["checklist_web_core.js", "checklist_web_core_bg.wasm",
    "future.js", "index.html", "main.js", "manifest.webmanifest", "style.css"]);
  assert.deepEqual(manifest.files[2], {path: "future.js", media_type: "text/javascript; charset=utf-8", bytes: 9,
    sha256: createHash("sha256").update("future.js").digest("hex")});
  assert.equal(build("--verify", folder).status, 0);
  writeFileSync(join(folder, "unlisted.js"), "unlisted");
  assert.equal(build("--verify", folder).status, 2);
});

test("the staging folder becomes exactly the release, and files of an earlier build go to the Trash", () => {
  const {folder, manifest} = release(), [stage, trash] = ["stage", "trash"].map(dir => join(mkdtempSync(join(tmpdir(), "web-stage-")), dir));
  mkdirSync(stage);
  mkdirSync(trash);
  writeFileSync(join(stage, "renamed.js"), "an earlier module");
  writeFileSync(join(stage, "main.js"), "an earlier version");
  symlinkSync(join(folder, "style.css"), join(stage, "style.css"));
  const run = build("--stage", folder, stage, trash);
  assert.equal(run.status, 0, run.stderr);
  assert.deepEqual(readdirSync(stage).sort(), [name, ...manifest.files.map(item => item.path)].sort());
  assert.equal(build("--verify", stage).status, 0);
  const [kept] = readdirSync(trash);
  assert.deepEqual([readdirSync(join(trash, kept)).sort(), readFileSync(join(trash, kept, "renamed.js"), "utf8")], [["renamed.js", "style.css"], "an earlier module"]);
  assert.equal(readFileSync(join(folder, "style.css"), "utf8"), "style.css", "the release itself is untouched");
  assert.equal(build("--stage", folder, stage, trash).status, 0);
  assert.equal(readdirSync(trash).length, 1, "a second run finds nothing to clear");
});

test("the browser receives a new script with its exact type and cannot read release metadata or extras", async t => {
  const {folder, source} = release();
  const server = await servePage(folder, new Map(), source);
  t.after(() => server.close());
  writeFileSync(join(source, "future.js"), "new bytes");
  assert.equal(build("--verify", folder, "--source", source).status, 2);
  writeFileSync(join(folder, "unlisted.js"), "unlisted");
  const response = await fetch(server.origin + "/future.js");
  assert.equal(response.status, 200);
  assert.equal(response.headers.get("content-type"), "text/javascript; charset=utf-8");
  assert.equal(await response.text(), "future.js");
  for (const path of [name, "unlisted.js", "build.sh", "other.test.js"]) {
    const refusal = await fetch(server.origin + "/" + path);
    assert.equal(refusal.status, 404, path);
    assert.equal(await refusal.text(), "");
  }
});

test("the verifier checks all fields, order, version, duplicates and required entries", () => {
  const {folder, path, manifest} = release();
  const faults = [
    m => { m.schema_version = true; }, m => { m.extra = true; }, m => { m.files = []; },
    m => { m.files.reverse(); }, m => { m.files.push(m.files.at(-1)); }, m => { m.files.pop(); },
    m => { m.files[0].extra = ""; }, m => { m.files[0].media_type = "text/plain"; },
    m => { m.files[0].bytes++; }, m => { m.files[0].sha256 = m.files[0].sha256.toUpperCase(); },
    m => { m.files[0].path = "../future.js"; },
  ];
  for (const fault of faults) {
    const copy = structuredClone(manifest);
    fault(copy);
    writeFileSync(path, JSON.stringify(copy));
    assert.equal(build("--verify", folder).status, 2, String(fault));
  }
  writeFileSync(path, JSON.stringify(manifest).replace("{", '{"schema_version":1,'));
  assert.equal(build("--verify", folder).status, 2);
});

test("same-length edits and symlinks are refused at packaging and verification", () => {
  const {source, publish} = fixture();
  symlinkSync("future.js", join(source, "alias.js"));
  assert.equal(publish().status, 2);
  const {folder} = release();
  const file = join(folder, "future.js");
  writeFileSync(file, "FUTURE.JS");
  assert.equal(build("--verify", folder).status, 2);
  const outside = join(folder, "..", "outside.js");
  renameSync(file, outside);
  writeFileSync(outside, "future.js");
  symlinkSync(outside, file);
  assert.equal(build("--verify", folder).status, 2);
});

test("a release with a forbidden name, missing core, unexpected binding or over 256 entries fails", () => {
  for (const bad of ["other.html", "other.webmanifest", "..js", "bad..js", "bad%2ejs.js", "bad\\name.js", "bad\n.js"]) {
    const {source, publish} = fixture();
    writeFileSync(join(source, bad), "");
    assert.equal(publish().status, 2, bad);
  }
  const {source, publish} = fixture();
  renameSync(join(source, "main.js"), join(source, "renamed.js"));
  assert.equal(publish().status, 2);
  const extra = fixture();
  writeFileSync(join(extra.staging, "unexpected.js"), "extra");
  assert.equal(extra.publish().status, 2);
  const many = fixture();
  for (let i = 0; i < 250; i++) writeFileSync(join(many.source, i + ".js"), "");
  assert.equal(many.publish().status, 2);
});

test("a list missing this web test fails in the affected runner before it executes any tests", () => {
  const run = spawnSync(process.execPath, [runner, fileURLToPath(new URL("core.test.js", import.meta.url))], {encoding: "utf8"});
  assert.equal(run.status, 1);
  assert.match(run.stderr, /Unlisted web tests: .*asset-manifest\.test\.js/);
});
