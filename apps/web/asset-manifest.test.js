import {strict as assert} from "node:assert";
import {createHash} from "node:crypto";
import {spawnSync} from "node:child_process";
import {mkdirSync, mkdtempSync, readFileSync, readdirSync, renameSync, symlinkSync, utimesSync, writeFileSync} from "node:fs";
import {tmpdir} from "node:os";
import {dirname, join} from "node:path";
import {test} from "node:test";
import {fileURLToPath} from "node:url";
import {servePage} from "./testing/take-server.js";

const here = dirname(fileURLToPath(import.meta.url));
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

function bundledFixture() {
  const root = mkdtempSync(join(tmpdir(), "web-bundle-"));
  const source = join(root, "apps", "web"), staging = join(root, "staging");
  mkdirSync(source, {recursive: true});
  mkdirSync(staging);
  const files = {
    "index.html": '<!doctype html><head>\n  <link rel="preload" href="checklist_web_core_bg.wasm" as="fetch" crossorigin>\n'
      + '  <link rel="stylesheet" href="tokens.css">\n  <link rel="stylesheet" href="style.css">\n'
      + '  <script type="module" src="main.js"></script>\n</head><body></body>\n',
    "manifest.webmanifest": "{}",
    "tokens.css": ":root { --ink: #111; }\n",
    "style.css": "body { color: var(--ink); }\n",
    "workspace-admin-a.css": ".a { color: red; }\n",
    "workspace-admin-b.css": ".b { color: blue; }\n",
    "host.js": "export const host = () => ({kind: 'web'});\n",
    "read.js": "import {host} from './host.js';\nexport const read = () => host().kind;\n",
    "helper.js": "import {read} from './read.js';\nexport const label = () => read() + ':ok';\n",
    "workspace-boot.js": "import {label} from './helper.js';\nexport const startWorkspace = () => label();\n",
    "workspace-admin.js": "import {read} from './read.js';\nexport const css = ['workspace-admin-a.css', 'workspace-admin-b.css'];\nexport const startAdmin = () => read();\n",
    "main.js": "import {host} from './host.js';\nexport async function boot() { return host().kind === 'desktop' ? (await import('./workspace-admin.js')).startAdmin() : (await import('./workspace-boot.js')).startWorkspace(); }\n",
  };
  for (const [file, body] of Object.entries(files)) writeFileSync(join(source, file), body);
  for (const file of ["checklist_web_core.js", "checklist_web_core_bg.wasm"]) writeFileSync(join(staging, file), file);
  return {root, source, staging, publish: () => build("--package", source, staging, root)};
}

test("bundler collapses startup CSS, lazy admin CSS and ES modules into chunks while preserving --verify --source", async () => {
  const {source, publish} = bundledFixture();
  const run = publish();
  assert.equal(run.status, 0, run.stderr);
  const folder = run.stdout.trim();
  const manifest = JSON.parse(readFileSync(join(folder, name), "utf8"));
  assert.deepEqual(manifest.files.map(item => item.path), [
    "checklist_web_core.js", "checklist_web_core_bg.wasm", "host.js", "index.html", "main.js",
    "manifest.webmanifest", "read.js", "style.css", "workspace-admin.css", "workspace-admin.js", "workspace-boot.js",
  ]);
  const html = readFileSync(join(folder, "index.html"), "utf8");
  assert.match(html, /<link rel="preload" href="checklist_web_core_bg\.wasm" as="fetch" crossorigin>/);
  assert.equal((html.match(/rel="stylesheet"/g) ?? []).length, 1);
  assert.match(readFileSync(join(folder, "style.css"), "utf8"), /--ink: #111;[\s\S]*color: var\(--ink\)/);
  assert.match(readFileSync(join(folder, "workspace-admin.css"), "utf8"), /\.a \{[\s\S]*\.b \{/);
  assert.match(readFileSync(join(folder, "workspace-admin.js"), "utf8"), /workspace-admin\.css/);
  assert.equal(build("--verify", folder, "--source", source).status, 0);
  writeFileSync(join(source, "tokens.css"), ":root { --ink: #222; }\n");
  assert.equal(build("--verify", folder, "--source", source).status, 2);
});

test("prune keeps the latest 3 hash packages (always including current) and retires older hashes to Trash", () => {
  const root = mkdtempSync(join(tmpdir(), "web-prune-"));
  const packages = join(root, "packages"), trash = join(root, "trash");
  mkdirSync(packages);
  mkdirSync(trash);
  const hashes = [1, 2, 3, 4, 5].map(n => String(n).repeat(64));
  hashes.forEach((hash, idx) => {
    const dir = join(packages, hash);
    mkdirSync(dir);
    writeFileSync(join(dir, "marker"), hash);
    const when = new Date(1_700_000_000_000 + idx * 10_000);
    utimesSync(dir, when, when);
  });
  mkdirSync(join(packages, ".incoming.active"));
  const run = build("--prune", packages, join(packages, hashes[0]), trash, "--keep", "3");
  assert.equal(run.status, 0, run.stderr);
  assert.equal(run.stdout.trim(), "2");
  assert.deepEqual(readdirSync(packages).sort(), [".incoming.active", hashes[0], hashes[3], hashes[4]].sort());
  const [bucket] = readdirSync(trash);
  assert.deepEqual(readdirSync(join(trash, bucket)).sort(), [hashes[1], hashes[2]].sort());
});

test("apps/web ES-module graph has zero static import cycles", () => {
  const names = readdirSync(here).filter(file => file.endsWith(".js") && !file.endsWith(".test.js")).sort();
  const nodeSet = new Set(names);
  const adj = new Map(names.map(file => {
    const src = readFileSync(join(here, file), "utf8");
    const deps = [...src.matchAll(/(?:^|\n)\s*(?:import|export)\s+(?:[^;"']*?\s+from\s+)?["'](\.\/[^"']+)["']/g)]
      .map(match => match[1].slice(2)).filter(dep => nodeSet.has(dep));
    return [file, deps];
  }));
  const state = new Map(), stack = [], cycles = [];
  function visit(node) {
    state.set(node, 1);
    stack.push(node);
    for (const dep of adj.get(node) ?? []) {
      if (state.get(dep) === 1) cycles.push([...stack.slice(stack.indexOf(dep)), dep].join(" -> "));
      else if (!state.has(dep)) visit(dep);
    }
    stack.pop();
    state.set(node, 2);
  }
  for (const file of names) if (!state.has(file)) visit(file);
  assert.deepEqual(cycles, [], `Static ES-module cycles found: ${cycles.join("; ")}`);
});

test("real apps/web package isolates admin from workspace and splits lazy chunks cleanly", () => {
  const root = mkdtempSync(join(tmpdir(), "web-real-bundle-"));
  const staging = join(root, "staging"), packages = join(root, "packages");
  mkdirSync(staging);
  mkdirSync(packages);
  for (const file of ["checklist_web_core.js", "checklist_web_core_bg.wasm"]) writeFileSync(join(staging, file), file);
  const run = build("--package", here, staging, packages);
  assert.equal(run.status, 0, run.stderr);
  const folder = run.stdout.trim();
  const manifest = JSON.parse(readFileSync(join(folder, name), "utf8"));
  const paths = manifest.files.map(item => item.path);
  assert.ok(paths.length <= 24, `expected collapsed manifest, got ${paths.length} files`);
  for (const expected of ["index.html", "style.css", "workspace-admin.css", "main.js", "workspace-boot.js",
    "workspace-admin.js", "media-chunk.js", "needs-you.js", "webcodecs-player.js"]) {
    assert.ok(paths.includes(expected), `missing expected chunk ${expected}`);
  }
  const html = readFileSync(join(folder, "index.html"), "utf8");
  assert.match(html, /<link rel="preload" href="checklist_web_core_bg\.wasm" as="fetch" crossorigin>/);
  assert.equal((html.match(/rel="stylesheet"/g) ?? []).length, 1);
  const mainJs = readFileSync(join(folder, "main.js"), "utf8");
  assert.match(mainJs, /import\("\.\/workspace-boot\.js"\)/);
  assert.match(mainJs, /import\("\.\/workspace-admin\.js"\)/);
  const adminJs = readFileSync(join(folder, "workspace-admin.js"), "utf8");
  assert.doesNotMatch(adminJs, /workspace-boot\.js/, "admin sheets must never import or parse workspace-boot.js");
  assert.match(adminJs, /workspace-admin\.css/);
  const wsJs = readFileSync(join(folder, "workspace-boot.js"), "utf8");
  assert.doesNotMatch(wsJs, /^import .*from "\.\/(media-chunk|needs-you|workspace-admin|webcodecs-player)\.js"/m);
});
