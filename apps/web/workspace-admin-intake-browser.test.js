import {test} from "node:test";
import assert from "node:assert/strict";
import {readFileSync, writeFileSync} from "node:fs";
import {join} from "node:path";
import {createServer} from "node:http";
import {fileURLToPath} from "node:url";
import {findBrowser, Tab} from "./testing/browser.js";

const browser = findBrowser();
const app = fileURLToPath(new URL(".", import.meta.url));
const css = ["tokens.css", "style.css", "workspace-admin-intake-style.css"];
const assets = new Set([...css, "dom.js", "workspace-admin-intake-page.js", "workspace-admin-intake-view.js"]);

function scenario(mountAdmin) {
  const root = document.querySelector("main");
  const cases = {
    empty: ["", "new_type starter"], retired: ["type", "restore"],
    home: ["type state round intake", "new_type starter edit review retire previous more new_round new_item links intake ready_set resume refresh"],
    type: ["starter", "save_type", "edit_type", "title definition rubric"],
    starter: ["starter", "enable_starter", "edit_title", "title"],
    adopt: ["", "adopt"], round: ["type", "create_round", "edit_title", "title"],
    item: ["", "create_item", "edit_title", "title"],
    links: ["item ticket", "previous more search previous_tickets more_tickets link unlink", "search_tickets", "search"],
    source: ["source intake", "preview resume", "edit_source", "text"],
    files: ["source", "choose_files preview", "edit_source", "mapping"],
    plan: ["slot row", "skip include confirm previous more another", "edit_row", "group"],
    capture: ["", "capture another"], ready: ["", "previous more publish"], receipt: ["", "retry_original check_receipt"],
  };
  const log = [];
  const labels = {type: "Animation takes", state: "Draft", round: "Forest walk", slot: "Take",
    item: "Round", ticket: "ST-7 · Review silhouettes", starter: "Story text", intake: "Partial · 2", source: "TSV"};
  let version = 0, state;
  function snapshot(status = "ready", message = "") {
    const [picks, actions, editor, inputs] = cases[state];
    const choices = {}, drafts = {};
    for (const key of picks.split(" ").filter(Boolean)) {
      drafts["select_" + key] = {ref: 36};
      choices[key] = [{ref: "a", label: labels[key], selected: true}, {ref: "b", label: "Alternative"}];
    }
    if (editor) drafts[editor] = Object.fromEntries(inputs.split(" ").map(key => [key, 256]));
    const section = {files: "source", capture: "plan", retired: "home", empty: "home"}[state] ?? state;
    const fields = {title: "Forest walk", definition: '{"name":"Story text"}', rubric: "Brief", text: "", mapping: "false"};
    const rows = [
      {title: "Wren · Walk north", detail: "Included · Take", ref: "a", selected: true},
      {title: "Wren · Walk south", detail: "Skipped", ref: "b", selected: false, problem: "Choose a slot to include this row."},
      {title: "Heron · Walk north", detail: "Captured"},
    ];
    const summary = {home: state === "empty" ? "No review types yet." : "", plan: "Plan 2 · 3 rows", ready: "2 items · Check the complete list before publishing."}[section];
    const display = {section, typeName: "Animation takes", roundName: "Forest walk", choices, fields, summary,
      rows: section === "plan" ? rows : section === "ready" ? rows.slice(0, 2).map(({title}) => ({title})) : []};
    const proposals = [...actions.split(" "), ...(section === "home" ? [] : ["home"])];
    return {version: "v" + ++version, proposals, drafts, status, message, display};
  }
  async function step(...args) {
    const [shown, name, values] = args;
    if (shown !== "v" + version) throw Error("Old snapshot");
    log.push(args);
    if (window.pause) await new Promise(resolve => { window.release = resolve; });
    if (window.rejectReply) throw Error("private failure");
    if (window.stale) return snapshot("stale", "This plan changed.");
    if (values) return snapshot("saved");
    return snapshot(name === "publish" ? "pending" : "ready");
  }
  window.mount = port => mountAdmin(root, port);
  window.log = log;
  window.at = key => root.querySelector('[data-key="' + key + '"]');
  window.press = key => at(key).click();
  window.edit = (key, value) => {
    key = "input-" + key;
    at(key).value = value;
    at(key).dispatchEvent(new Event("input", {bubbles: true}));
  };
  window.show = key => {
    window.page?.destroy();
    state = key;
    window.page = mountAdmin(root, key && {area: "intake", read: () => snapshot(), draft: step, propose: step});
  };
  show("home");
}

function serve({url}, res) {
  const name = url.slice(1);
  res.setHeader("Content-Security-Policy", "default-src 'none'; script-src 'self'; style-src 'self'");
  res.setHeader("Content-Type", (name.endsWith(".css") ? "text/css" : name ? "text/javascript" : "text/html") + "; charset=utf-8");
  if (name === "large.css") return res.end(":root { --text-scale: 1.5; }");
  if (!name || name === "large") {
    res.setHeader("Content-Type", "text/html; charset=utf-8");
    return res.end('<!doctype html><meta charset="utf-8">' + (name ? [...css, "large.css"] : css).map(path =>
    '<link rel="stylesheet" href="' + path + '">').join("") + '<main></main><script type="module" src="run.js"></script>');
  }
  if (name === "run.js") return res.end('import {mountAdmin} from "./workspace-admin-intake-page.js"; (' + scenario + ')(mountAdmin);');
  if (assets.has(name)) return res.end(readFileSync(join(process.env.CHECKLIST_WEB_PACKAGE || app, name)));
  res.writeHead(404).end();
}

const idle = () => Boolean(document.querySelector('[aria-busy="false"]'));
async function setup(t, width = 780, scheme = "light") {
  const server = createServer(serve);
  t.after(() => { server.closeAllConnections(); server.close(); });
  await new Promise(resolve => server.listen(0, "127.0.0.1", resolve));
  const tab = await Tab.open(browser, {width, height: 960});
  t.after(async () => {
    await tab.close();
    assert.deepEqual(tab.problems, []);
  });
  const features = [{name: "prefers-color-scheme", value: scheme}];
  const location = new URL(width === 320 ? "/large" : "/", "http://127.0.0.1:" + server.address().port);
  await tab.send("Emulation.setEmulatedMedia", {features});
  await tab.send("Page.navigate", {url: location.href});
  await tab.until("intake controls", () => !!document.querySelector('[data-key="new_type"]'));
  assert.equal(await tab.run(() => matchMedia("(prefers-color-scheme: dark)").matches), scheme === "dark");
  return tab;
}

async function proof(tab, name) {
  if (process.env.INTAKE_PROOF) writeFileSync(join(process.env.INTAKE_PROOF, name + ".png"), await tab.picture());
}

test("Media intake presents only offered controls, paged rows and the ready set", {skip: !browser}, async t => {
  const tab = await setup(t);
  await proof(tab, "setup-light");
  for (const [page, keys] of Object.entries({
    home: "starter new_type edit review retire previous more new_round new_item links intake resume ready_set refresh",
    empty: "new_type", retired: "restore", starter: "enable_starter", type: "save_type", adopt: "adopt", round: "create_round", item: "create_item",
    links: "search link unlink previous_tickets more_tickets", files: "choose_files preview", source: "resume",
    plan: "row-b include skip confirm more previous another", capture: "capture", ready: "publish", receipt: "check_receipt retry_original",
  })) {
    await tab.run(key => show(key), page);
    await tab.until(page, idle);
    assert.equal(await tab.run(() => document.querySelectorAll('input[type="file"],a,img').length), 0);
    if (page === "empty") {
      assert.match(await tab.run(() => document.body.innerText), /No review types/);
      assert.equal(await tab.run(() => !!at("new_round")), false);
    }
    if (page === "plan") {
      assert.match(await tab.run(() => document.body.innerText), /Skipped/);
      assert.equal(await tab.run(() => !!at("capture")), false);
      await proof(tab, "plan-light");
    }
    for (const key of keys.split(" ")) {
      await tab.run(id => press(id), key);
      await tab.until(key, idle);
      const call = await tab.run(() => log.at(-1));
      if (key === "row-b") assert.deepEqual(call.slice(1), ["select_row", {ref: "b"}]);
      else assert.deepEqual(call.slice(1), [key]);
    }
  }
});

test("Media intake preserves concurrent edits, refuses stale drafts and guards double presses", {skip: !browser}, async t => {
  const tab = await setup(t);
  await tab.run(() => show("source"));
  await tab.run(() => { window.pause = true; edit("text", "story"); });
  await tab.until("autosave", () => Boolean(window.release));
  await tab.run(() => {
    edit("text", "bird\tnorth\nwren\twest");
    press("preview");
    press("preview");
    window.pause = false;
    release();
  });
  await tab.until("proposal", idle);
  assert.deepEqual(await tab.run(() => log.map(args => args.slice(1))),
    [["edit_source", {text: "story"}], ["edit_source", {text: "bird\tnorth\nwren\twest"}], ["preview"]]);
  await tab.run(() => { window.stale = true; edit("text", "different"); press("preview"); });
  await tab.until("changed", () => document.body.innerText.includes("This plan changed."));
  assert.equal(await tab.run(() => log.length), 4);
  await tab.run(() => { window.stale = false; edit("text", "🍂".repeat(65)); press("preview"); });
  await tab.until("byte limit", () => document.body.innerText.includes("Shorten"));
  assert.equal(await tab.run(() => log.length), 4);
});

test("Media intake keyboard, large text and narrow dark layout", {skip: !browser}, async t => {
  const tab = await setup(t, 320, "dark");
  assert.equal(await tab.run(() => getComputedStyle(document.documentElement).fontSize), "22.5px");
  for (const key of ["home", "type", "links", "files", "ready", "plan"]) {
    await tab.run(key => show(key), key);
    await tab.until(key, idle);
    assert.ok(await tab.run(() => document.documentElement.scrollWidth <= innerWidth), key);
    if (key === "ready") await proof(tab, "ready-dark-large");
  }
  await tab.run(() => at("row-b").focus());
  for (const type of ["keyDown", "keyUp"]) await tab.send("Input.dispatchKeyEvent",
    {type, key: "Enter", code: "Enter", windowsVirtualKeyCode: 13, text: type === "keyDown" ? "\r" : ""});
  await tab.until("keyboard selection", () => log.length === 1);
  assert.equal(await tab.run(() => document.activeElement.dataset.key), "row-b");
  assert.deepEqual(await tab.run(() => log[0].slice(1)), ["select_row", {ref: "b"}]);
});

test("Receipt loss removes protected content, reads once, never replays, ignores late results", {skip: !browser}, async t => {
  const tab = await setup(t);
  await tab.run(() => show("ready"));
  await tab.run(() => { window.rejectReply = true; press("publish"); });
  await tab.until("failed", () => document.body.innerText.includes("Read again"));
  assert.doesNotMatch(await tab.run(() => document.body.innerText), /Wren|Forest walk|private/);
  await tab.run(() => { window.rejectReply = false; document.querySelector("button").click(); });
  await tab.until("refreshed", () => !!at("publish"));
  assert.equal(await tab.run(() => log.length), 1);
  await tab.run(() => { window.pause = true; press("publish"); });
  await tab.until("confirmation pending", () => !!window.release);
  await tab.run(() => { page.destroy(); release(); });
  assert.equal(await tab.run(() => document.body.innerText), "");
  await tab.run(() => {
    window.loading = mount({area: "intake", read: () => new Promise(() => {}), draft: () => {}, propose: () => {}});
  });
  assert.match(await tab.run(() => document.body.innerText), /Loading/);
  await tab.run(() => { loading.destroy(); show(null); });
  assert.match(await tab.run(() => document.body.innerText), /Use Native/);
});
