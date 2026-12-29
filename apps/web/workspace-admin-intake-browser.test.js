import {test} from "node:test";
import assert from "node:assert/strict";
import {existsSync, readFileSync, writeFileSync} from "node:fs";
import {join} from "node:path";
import {createServer} from "node:http";
import {fileURLToPath} from "node:url";
import {findBrowser, Tab} from "./testing/browser.js";

const browser = findBrowser();
const source = process.env.CHECKLIST_WEB_PACKAGE || fileURLToPath(new URL(".", import.meta.url));
const bundled = existsSync(join(source, "workspace-admin.css"));
const css = bundled ? ["style.css", "workspace-admin.css"] : ["tokens.css", "style.css", "workspace-admin-intake-style.css"];
const assets = new Set(bundled
  ? [...css, "host.js", "read.js", "workspace-admin.js", "workspace-admin-intake-page.js"]
  : [...css, "dom.js", "web-helpers.js", "workspace-admin-controller.js", "workspace-admin-intake-page.js", "workspace-admin-intake-view.js"]);

function scenario(mountAdmin) {
  const root = document.querySelector("main");
  const cases = {
    empty: ["", "new_type starter"], retired: ["type state round", "restore open_retained_round"],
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
  let version = 0, state, accepted, slot;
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
    Object.assign(fields, accepted);
    if (choices.slot) for (const option of choices.slot) option.selected = option.ref === slot;
    const rows = [
      {title: "Wren · Walk north", detail: "Included · Take", ref: "a", selected: true},
      {title: "Wren · Walk south", detail: "Skipped", ref: "b", selected: false, problem: "Choose a slot to include this row."},
      {title: "Heron · Walk north", detail: "Captured"},
    ];
    const summary = {home: state === "empty" ? "No review types yet." : "", plan: "Plan 2 · 3 rows", ready: "2 items · Check the complete list before publishing."}[section];
    const display = {section, typeName: "Animation takes", roundName: "Forest walk", choices, fields, summary,
      rows: section === "plan" ? rows : section === "ready" ? rows.slice(0, 2).map(({title}) => ({title})) : []};
    const proposals = [...actions.split(" "), ...(section === "home" ? [] : ["home"])];
    varyOffers(section, fields, rows, proposals);
    return {version: "v" + ++version, proposals, drafts, status, message, display};
  }
  function varyOffers(section, fields, rows, proposals) {
    if (window.dynamic) {
      if (section === "plan") {
        if (!fields.group) proposals.splice(proposals.indexOf("confirm"), 1);
        else rows[0].detail = "Included · " + fields.group;
      }
      if (section === "source" && !fields.text) proposals.splice(proposals.indexOf("preview"), 1);
    }
  }
  function refusal() {
    if (window.rejectReply) throw Error("private failure");
    if (window.replaceTarget) slot = "b";
    if (window.stale) return snapshot("stale", "This plan changed.");
    if (window.refusal) return snapshot(window.refusal);
  }
  async function step(...args) {
    const [shown, name, values] = args;
    if (shown !== "v" + version) throw Error("Old snapshot");
    log.push(args);
    if (window.pause) await new Promise(resolve => { window.release = resolve; });
    const refused = refusal();
    if (refused) return refused;
    if (name === "select_slot") slot = values.ref;
    if (name === "include") window.effect = [slot, accepted.group];
    if (values && !name.startsWith("select_")) Object.assign(accepted, values);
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
    accepted = {};
    slot = "a";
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
  if (assets.has(name)) return res.end(readFileSync(join(source, name)));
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
    empty: "new_type", retired: "restore open_retained_round", starter: "enable_starter", type: "save_type", adopt: "adopt", round: "create_round", item: "create_item",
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
    if (page === "retired") {
      assert.equal(await tab.run(() => !!(at("links") || at("new_round") || at("intake"))), false);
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
  assert.match(await tab.run(() => document.body.innerText), /Check your connection/);
});

test("An over-limit group never leaves a different slot selected from the one used by Include", {skip: !browser}, async t => {
  const tab = await setup(t);
  await tab.run(() => show("plan"));
  await tab.run(() => {
    edit("group", "🍂".repeat(65));
    at("select_slot").value = "b";
    at("select_slot").dispatchEvent(new Event("change", {bubbles: true}));
  });
  await tab.until("group needs correction", () => document.body.innerText.includes("Shorten"));
  assert.deepEqual(await tab.run(() => [at("select_slot").value, at("input-group").value, log.length]), ["a", "🍂".repeat(65), 0]);
  await tab.run(() => { edit("group", "Bird"); press("include"); });
  await tab.until("Include", () => !!window.effect);
  assert.deepEqual(await tab.run(() => effect), ["a", "Bird"]);
  await tab.run(() => {
    at("select_slot").value = "b";
    at("select_slot").dispatchEvent(new Event("change", {bubbles: true}));
  });
  await tab.until("Alternate", () => at("select_slot").value === "b");
  await tab.run(() => press("include"));
  await tab.until("new slot", () => effect[0] === "b");
});

test("A changed draft shows fresh row details and offers before any new proposal", {skip: !browser}, async t => {
  const tab = await setup(t);
  await tab.run(() => { window.dynamic = true; show("plan"); });
  assert.equal(await tab.run(() => !!at("confirm")), false);
  await tab.run(() => { edit("group", "Bird"); press("include"); });
  await tab.until("new offer", () => !!at("confirm"));
  assert.match(await tab.run(() => document.body.innerText), /Included · Bird/);
  assert.equal(await tab.run(() => log.length), 1);
  await tab.run(() => show("source"));
  await tab.run(() => { edit("text", "Tab\tseparated"); at("input-text").focus(); at("input-text").setSelectionRange(2, 5); });
  await tab.until("Preview", () => !!at("preview"));
  assert.deepEqual(await tab.run(() => [document.activeElement.dataset.key, at("input-text").selectionEnd]), ["input-text", 5]);
  await tab.run(() => edit("text", ""));
  await tab.until("Preview withdrawn", () => !at("preview"));
});

test("Stale and refused draft replies keep newer typing and show fallback feedback without replay", {skip: !browser}, async t => {
  const tab = await setup(t);
  for (const status of ["stale", "refused"]) {
    await tab.run(value => { window.pause = true; window.release = null; window.refusal = value; show("source"); }, status);
    await tab.run(() => { at("input-text").focus(); edit("text", "first"); });
    await tab.until("saving", () => !!window.release);
    await tab.run(() => { edit("text", "newer"); window.pause = false; release(); });
    await tab.until("notice", () => !!document.querySelector('[role="alert"]')?.textContent);
    assert.deepEqual(await tab.run(() => [document.activeElement.dataset.key, at("input-text").value]), ["input-text", "newer"]);
  }
  assert.deepEqual(await tab.run(() => log.map(call => call[1])), ["edit_source", "edit_source"]);
});

async function keyPress(tab, key) {
  const enter = key === "Enter";
  for (const type of ["keyDown", "keyUp"]) {
    await tab.send("Input.dispatchKeyEvent", {type, key, code: enter ? "Enter" : "KeyX",
      windowsVirtualKeyCode: enter ? 13 : 88, text: type === "keyDown" ? (enter ? "\r" : key) : ""});
  }
}

test("Pasting during a save that withdraws Preview automatically saves the newer TSV", {skip: !browser}, async t => {
  const tab = await setup(t);
  await tab.run(() => { window.dynamic = true; show("source"); });
  await tab.run(() => edit("text", "Bird\tNorth"));
  await tab.until("Preview available", () => !!at("preview"));
  await tab.run(() => { window.pause = true; edit("text", ""); });
  await tab.until("clear pending", () => !!window.release);
  await tab.run(() => { edit("text", "Heron\tSouth"); window.pause = false; release(); });
  await tab.until("new paste accepted", () => log.length === 3 && !!at("preview"));
  assert.deepEqual(await tab.run(() => log.map(call => call.slice(1))), [
    ["edit_source", {text: "Bird\tNorth"}], ["edit_source", {text: ""}], ["edit_source", {text: "Heron\tSouth"}],
  ]);
  assert.equal(await tab.run(() => at("input-text").value), "Heron\tSouth");
});

async function waitingGroup(tab, status) {
  await tab.run(value => {
    window.dynamic = true; window.pause = true; window.release = null; window.refusal = value;
    log.length = 0;
    show("plan");
  }, status);
  await tab.run(() => { at("input-group").focus(); edit("group", "Wren"); });
  await tab.until("save pending", () => !!window.release);
  await tab.run(() => at("input-group").setSelectionRange(1, 4));
  await keyPress(tab, "Enter");
  await tab.until("waiting for save", () => !!document.querySelector('[aria-busy="true"]'));
}

test("Enter waiting for a changed, refused or stale save restores keyboard focus and selection", {skip: !browser}, async t => {
  const tab = await setup(t);
  for (const status of ["refused", "stale", null]) {
    await waitingGroup(tab, status);
    await tab.run(() => { window.pause = false; release(); });
    await tab.until("press cancelled", idle);
    assert.deepEqual(await tab.run(() => [document.activeElement.dataset.key, document.activeElement.selectionStart,
      document.activeElement.selectionEnd]), ["input-group", 1, 4], status);
    await keyPress(tab, "x");
    assert.equal(await tab.run(() => at("input-group").value), "Wx");
    assert.deepEqual(await tab.run(() => log.map(call => call[1])), ["edit_row"]);
  }
});

test("A later Group edit survives a changed reply and needs a fresh Include", {skip: !browser}, async t => {
  const tab = await setup(t);
  await tab.run(() => { window.dynamic = true; window.pause = true; show("plan"); });
  await tab.run(() => edit("group", "First"));
  await tab.until("first held", () => !!window.release);
  await tab.run(() => { edit("group", "Second"); press("include"); window.pause = false; release(); });
  await tab.until("second saved", () => document.body.innerText.includes("Included · Second"));
  assert.deepEqual(await tab.run(() => log.map(call => call[1])), ["edit_row", "edit_row"]);
  await tab.run(() => press("include"));
  await tab.until("fresh Include", () => !!window.effect);
  assert.deepEqual(await tab.run(() => effect), ["a", "Second"]);
});

test("A cancelled Enter never copies the old group into a replacement target", {skip: !browser}, async t => {
  const tab = await setup(t);
  await waitingGroup(tab, "stale");
  await tab.run(() => { window.replaceTarget = true; window.pause = false; release(); });
  await tab.until("replacement", () => !!document.querySelector("textarea[readonly]"));
  assert.deepEqual(await tab.run(() => [document.activeElement.dataset.key, at("select_slot").value,
    at("input-group").value, document.querySelector("textarea[readonly]").value]), ["heading", "b", "", "Wren"]);
  assert.deepEqual(await tab.run(() => log.map(call => call[1])), ["edit_row"]);
});
