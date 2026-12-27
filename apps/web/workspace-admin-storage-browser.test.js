import assert from "node:assert/strict";
import {execFileSync} from "node:child_process";
import {readFileSync, writeFileSync} from "node:fs";
import http from "node:http";
import {join} from "node:path";
import {test} from "node:test";
import {fileURLToPath} from "node:url";
import {Tab, findBrowser} from "./testing/browser.js";
import {packageDirectory} from "./testing/web-core.js";

const app = fileURLToPath(new URL(".", import.meta.url));
const folder = packageDirectory(), browser = findBrowser();
const skip = !browser || !folder ? "Build the web package and install Chromium" : false;
const files = ["tokens.css", "style.css", "dom.js", "workspace-admin-storage-page.css",
  "workspace-admin-storage-view.js", "workspace-admin-storage-page.js"];

async function fixture(scale) {
  execFileSync("python3", ["-B", join(app, "asset_manifest.py"), "--verify", folder]);
  const assets = new Map(files.map(name => {
    const bytes = readFileSync(join(folder, name));
    assert.deepEqual(bytes, readFileSync(join(app, name)), "Rebuild " + name);
    return ["/" + name, bytes];
  }));
  assets.set("/scale.css", Buffer.from(":root { --text-scale: " + scale + "; }"));
  const styles = [...files, "scale.css"].filter(name => name.endsWith(".css")).map(name => '<link rel="stylesheet" href="/' + name + '">').join("");
  const server = http.createServer(({url}, response) => {
    response.setHeader("Content-Security-Policy", "default-src 'none'; script-src 'self'; style-src 'self'");
    if (url === "/") return response.writeHead(200, {"content-type": "text/html; charset=utf-8"})
      .end('<!doctype html><html lang="en"><head>' + styles + '</head><body><main></main></body></html>');
    if (!assets.has(url)) return response.writeHead(404).end();
    response.writeHead(200, {"content-type": url.endsWith(".css") ? "text/css" : "text/javascript"}).end(assets.get(url));
  });
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  return {url: "http://127.0.0.1:" + server.address().port, stop: () => server.close()};
}

async function install() {
  const {mountAdmin} = await import("./workspace-admin-storage-page.js");
  const root = document.querySelector("main");
  const state = {version: 0, calls: [], keep: "2"};
  const group = (title, actions, other = {}) => ({title, actions, values: {}, rows: [], facts: [], ...other});
  const facts = pairs => pairs.map(([label, value]) => ({label, value}));
  const home = () => [
    group("Backup needs attention", ["open_ticket", "open_request", "open_note", "dismiss_warning"], {
      tone: "warning", detail: "A required file is missing. Review the affected ticket before the next backup.",
    }),
    group("Storage health", ["create_backup", "refresh"], {facts: facts([
      ["Last verified backup", "Dec 26, 2026 at 6:10 PM"], ["Last rehearsal", "Dec 24, 2026 at 2:10 PM"],
      ["Automatic backups", "Scheduled"], ["Next backup", "Today at 6:10 PM"],
      ["Managed files", "68.4 GB"], ["Retained backups", "28.7 GB"],
    ])}),
    group("Retention", ["save_retention", "preview_prune", "preview_incomplete"], {
      editor: "edit_retention", values: {keep: state.keep},
    }),
    group("Projects", ["show_projects", "check_catalog"]),
  ];
  function snapshot(status = "ready") {
    const groups = state.groups ?? home();
    const proposals = groups.flatMap(g => g.actions).filter(name => name !== state.omit);
    return Object.freeze({version: "v" + ++state.version, display: {title: state.title ?? "Storage and backups", groups},
      drafts: {edit_retention: {keep: 10}, select_backup: {ref: 36}, edit_cleanup: {done: 5, purge: 5, days: 5},
        edit_archive: {preset: 40, threshold: 20, budget: 20, unit: 5}},
      proposals, message: state.message ?? "", status});
  }
  const port = Object.freeze({
    area: "storage",
    read() { state.calls.push(["read"]); return snapshot(); },
    async draft(...args) {
      state.calls.push(args);
      if (state.pause) await new Promise(resolve => { state.resume = resolve; });
      state.keep = args[2].keep ?? state.keep;
      return snapshot(state.reject ? "stale" : "saved");
    },
    async propose(...args) {
      state.calls.push(args);
      if (state.lost) throw Error("reply lost");
      if (args[1] === "preview_prune") {
        state.title = "Retained backups";
        state.groups = [group("1 eligible to prune", ["back", "apply_prune"], {
          facts: facts([["Preview digest", "a".repeat(64)]]), selection: "select_backup",
          rows: [{title: "Dec 18 · <button>untrusted</button>", detail: "Complete · Eligible", ref: "opaque-row"}],
        })];
      }
      return snapshot("recorded");
    },
  });
  Object.assign(window, {state, root, group, port, mountAdmin, pageDesk: mountAdmin(root, port),
    press: name => root.querySelector('[data-key="' + name + '"]').click(),
    edit: (name, value) => {
      const input = root.querySelector('[name="' + name + '"]');
      input.value = value;
      input.dispatchEvent(new Event("input", {bubbles: true}));
    }});
}

async function pressEnter(tab) {
  for (const type of ["keyDown", "keyUp"]) {
    await tab.send("Input.dispatchKeyEvent", {type, key: "Enter", code: "Enter", windowsVirtualKeyCode: 13,
      text: type === "keyDown" ? "\r" : ""});
  }
}

async function proof(tab, name) {
  if (process.env.STORAGE_PROOF) writeFileSync(join(process.env.STORAGE_PROOF, name + ".png"), await tab.picture());
  assert.ok(await tab.run(() => root.scrollWidth <= innerWidth && [...root.querySelectorAll("input,select,button")]
    .every(node => node.getBoundingClientRect().right <= innerWidth && node.scrollWidth <= node.clientWidth + 1)));
}

for (const [width, scale, theme] of [[900, 1, "light"], [350, 1.5, "dark"]]) {
  test("packaged Storage, " + theme + ", " + width, {skip}, async t => {
    const host = await fixture(scale);
    t.after(host.stop);
    const tab = await Tab.open(browser, {width, height: 1100});
    t.after(() => tab.close());
    await tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: theme}]});
    await tab.send("Page.navigate", {url: host.url});
    await tab.until("document", () => document.readyState === "complete" && !!document.querySelector("main"));
    await tab.run(install);
    assert.equal(await tab.run(() => matchMedia("(prefers-color-scheme: dark)").matches), theme === "dark");
    await proof(tab, theme);
    await editing(tab);
    await review(tab, theme);
    await controls(tab);
    await policies(tab);
    await recovery(tab);
    assert.deepEqual(tab.problems, []);
  });
}

async function editing(tab) {
  await tab.run(() => {
    state.pause = true;
    edit("keep", "3");
    edit("keep", "35");
    const save = root.querySelector('[data-key="save_retention"]');
    save.click();
    save.click();
    state.pause = false;
    state.resume();
  });
  await tab.until("one save", () => state.calls.length >= 4);
  assert.deepEqual(await tab.run(() => state.calls), [["read"], ["v1", "edit_retention", {keep: "3"}],
    ["v2", "edit_retention", {keep: "35"}], ["v3", "save_retention"]]);
  await tab.run(() => {
    state.reject = true;
    edit("keep", "9");
    press("save_retention");
  });
  assert.equal(await tab.run(() => state.calls.at(-1)[1]), "edit_retention");
}

async function review(tab, theme) {
  await tab.run(() => {
    state.reject = false;
    root.querySelector('[data-key="preview_prune"]').focus();
  });
  await pressEnter(tab);
  await tab.until("preview", () => root.textContent.includes("Preview digest"));
  assert.equal(await tab.run(() => document.activeElement.tagName), "H1");
  assert.equal(await tab.run(() => root.querySelectorAll("button button").length), 0);
  await proof(tab, theme + "-prune");
  await tab.run(() => press("opaque-row"));
  assert.deepEqual(await tab.run(() => state.calls.at(-1)), ["v6", "select_backup", {ref: "opaque-row"}]);
  await tab.run(() => press("apply_prune"));
  assert.deepEqual(await tab.run(() => state.calls.at(-1)), ["v7", "apply_prune"]);
}

async function controls(tab) {
  const names = ["refresh", "back", "create_backup", "preview_incomplete", "retire_incomplete", "dismiss_warning",
    "open_ticket", "open_note", "open_request", "show_projects", "check_catalog", "check_files", "record_missing",
    "preview_restore", "prepare_restore", "save_export", "export_backup", "export_project", "select_export",
    "show_history", "pin_backup", "unpin_backup", "retire_protection", "check_operation", "retry_original",
    "load_receipts", "load_jobs", "cancel_job", "retry_job", "undo_archive", "previous_page", "next_page",
    "more_files", "more_receipts", "more_results", "show_cache", "show_objects", "show_items"];
  const offered = await tab.run(async actions => {
    state.groups = [group("Isolated copy", actions, {detail: "The active installation stays unchanged.",
      facts: [{label: "Manifest", value: "f".repeat(64)}]})];
    press("back");
    await Promise.resolve();
    const seen = [];
    for (const name of actions) {
      const before = state.version;
      press(name);
      await Promise.resolve();
      if (JSON.stringify(state.calls.at(-1)) === JSON.stringify(["v" + before, name])) seen.push(name);
    }
    return seen;
  }, names);
  assert.deepEqual(offered, names);
}

async function policies(tab) {
  await tab.run(() => {
    state.groups = [
      group("Archive storage", ["save_archive"], {editor: "edit_archive",
        values: {preset: "keep_originals", threshold: "24", budget: "50", unit: "mib"}}),
      group("Closed tickets", ["save_cleanup"], {editor: "edit_cleanup", values: {done: "true", purge: "false", days: "7"}}),
      group("Cleanup receipt", ["retry_job", "cancel_job", "undo_archive", "check_operation"], {tone: "receipt"}),
    ];
    state.omit = "cancel_job";
    press("back");
  });
  assert.equal(await tab.run(() => !!root.querySelector('[data-key="cancel_job"]')), false);
  await tab.run(() => { edit("budget", "200"); press("save_archive"); });
  assert.deepEqual(await tab.run(() => state.calls.at(-2)[2]), {preset: "keep_originals", threshold: "24", budget: "200", unit: "mib"});
  await tab.run(() => { root.querySelector('[name="purge"]').click(); press("save_cleanup"); });
  assert.deepEqual(await tab.run(() => state.calls.at(-2)[2]), {done: "true", purge: "true", days: "7"});
}

async function recovery(tab) {
  const lost = await tab.run(async () => {
    state.lost = true;
    press("undo_archive");
    await new Promise(r => setTimeout(r, 0));
    const blank = !root.textContent.includes("Closed tickets");
    state.lost = false;
    state.groups = [];
    root.querySelector("button").click();
    await new Promise(r => setTimeout(r, 0));
    return [blank, state.calls.at(-1), root.textContent.includes("No storage details")];
  });
  assert.deepEqual(lost, [true, ["read"], true]);
  assert.equal(await tab.run(async () => {
    pageDesk.destroy();
    const unavailable = mountAdmin(root, null);
    if (!root.textContent.includes("Use Native")) return false;
    unavailable.destroy();
    const pending = mountAdmin(root, {...port, read: () => new Promise(resolve => { state.release = resolve; })});
    if (!root.textContent.includes("Loading storage")) return false;
    pending.destroy();
    state.release(port.read());
    await new Promise(r => setTimeout(r, 0));
    return !root.hasChildNodes();
  }), true);
}
