import assert from "node:assert/strict";
import {existsSync, readFileSync} from "node:fs";
import {homedir} from "node:os";
import {join} from "node:path";
import {after, before, test} from "node:test";
import {fileURLToPath, pathToFileURL} from "node:url";

// Load the production registry, event stream, bridge, stylesheet and page. Only the desk is scripted.
const source = process.env.CHECKLIST_WEB_PACKAGE || fileURLToPath(new URL("./", import.meta.url));
const driver = process.env.PLAYWRIGHT_CORE || join(homedir(), ".local/opt/playwright-cli/node_modules/playwright-core/index.mjs");
const skip = !existsSync(driver) && "Playwright unavailable";
let browser;
before(async () => {
  if (skip) return;
  const engines = await import(pathToFileURL(driver));
  browser = process.env.ROUNDS_WEBKIT ? await engines.webkit.launch({executablePath: process.env.ROUNDS_WEBKIT}) :
    await engines.chromium.launch();
});
after(async () => browser?.close());

function model(area) {
  const name = {name: "name", label: "Project name", kind: "text", value: "Old"};
  const identity = {draft: "edit_identity", title: "Identity", fields: [name], actions: [{name: "save_identity", label: "Save"}]};
  const retention = {editor: "edit_retention", title: "Retention", values: {keep: "2"}, actions: ["save_retention"],
    rows: [], facts: []};
  return {
    settings: {display: {title: "Example", section: "identity", sections: [], groups: [identity]},
      drafts: {edit_identity: {name: 200}}, proposals: ["save_identity"]},
    storage: {display: {title: "Example", scope: "one", groups: [retention]},
      drafts: {edit_retention: {keep: 10}}, proposals: ["save_retention"]},
    intake: {display: {section: "item", roundName: "Round", choices: {}, rows: [], fields: {title: "Old"}},
      drafts: {edit_title: {title: 256}}, proposals: ["create_item"]},
    rounds: {display: {target: "one", title: "Round", section: "context", fields: {direction: "Old"}},
      drafts: {edit_round: {direction: 200}}, proposals: ["approve_direction"]},
  }[area];
}

async function install({area, form}) {
  const {useHost} = await import("./host.js");
  const {startAdmin} = await import("./workspace-admin.js");
  const requests = ["admin_read", "admin_draft", "admin_propose"];
  const start = {surface: "administration", area};
  const state = window.state = {calls: [], form, versions: [], serial: 0};
  useHost({kind: "desktop", capabilities: {version: "1", start, requests},
    async request(kind) { state.calls.push({kind}); },
    async fetch(path, {signal}) {
      if (path !== "/v1/events") throw Error(path);
      return new Response(new ReadableStream({start(controller) {
        state.frame = type => controller.enqueue(new TextEncoder().encode("event: " + type + "\nid: view_" + ++state.serial + "\n\n"));
        signal.addEventListener("abort", () => controller.close());
      }}), {headers: {"Content-Type": "text/event-stream"}});
    }});
  window.__checklistHost = {version: 1, capabilities: ["admin_v1", ...requests], async request(kind, fields) {
    state.calls.push({kind, ...fields});
    if (kind === state.hold) {
      state.hold = null;
      await new Promise(resolve => { state.release = resolve; });
    }
    if (state.revoked) throw Error("Access ended");
    let status = "ready";
    if (kind === "admin_draft") {
      const group = form.display.groups[0];
      const values = JSON.parse(fields.values);
      if (area === "storage") group.values = values;
      else group.fields[0].value = values.name;
      status = "saved";
    }
    if (kind === "admin_propose") status = "recorded";
    const snapshot = state.repeat ? state.versions.at(-1) : crypto.randomUUID();
    state.versions.push(snapshot);
    return {area, snapshot, schema: "1", payload: JSON.stringify({...form, status, message: ""})};
  }};
  await startAdmin();
}

async function open(t, area) {
  const page = await browser.newPage();
  const errors = [];
  t.after(async () => {
    await page.close();
    assert.deepEqual(errors, []);
  });
  page.on("pageerror", error => errors.push(error.message));
  page.setDefaultTimeout(4000);
  await page.route("**/*", route => {
    const url = new URL(route.request().url());
    if (url.origin !== "https://desk.test") return route.abort();
    if (url.pathname === "/") return route.fulfill({contentType: "text/html", body: "<!doctype html><body></body>"});
    const file = url.pathname.slice(1);
    if (!/^[a-z0-9_-]+\.(js|css)$/.test(file)) return route.abort();
    return route.fulfill({body: readFileSync(join(source, file)), contentType: file.endsWith(".js") ? "text/javascript" : "text/css"});
  });
  await page.goto("https://desk.test/");
  await page.evaluate(install, {area, form: model(area)});
  await page.waitForSelector("input, textarea");
  return page;
}

async function enter(page, value, frame) {
  await page.evaluate(({value, frame}) => {
    const input = document.querySelector("input, textarea");
    input.focus();
    input.value = value;
    input.dispatchEvent(new Event("input", {bubbles: true}));
    if (frame) state.frame(frame);
  }, {value, frame});
}

async function refreshed(page, expected) {
  await page.waitForFunction(() => state.calls.filter(x => x.kind === "admin_read").length >= 2 &&
    document.querySelector("input, textarea"));
  assert.equal(await page.locator("input, textarea").first().inputValue(), expected);
}

async function save(page, key, expected) {
  await page.locator('[data-key="' + key + '"]').click();
  await page.waitForFunction(() => state.calls.at(-1).kind === "admin_propose");
  const {calls, versions} = await page.evaluate(() => ({calls: state.calls, versions: state.versions}));
  const [draft, proposal] = calls.slice(-2);
  assert.equal(draft.kind, "admin_draft");
  assert.deepEqual(JSON.parse(draft.values), expected);
  assert.equal(draft.snapshot, versions.at(-3));
  assert.equal(proposal.snapshot, versions.at(-2));
  assert.equal(proposal.control, key);
  assert.equal(calls.filter(x => x.kind === "admin_propose").length, 1);
  assert.equal(new Set(versions).size, versions.length);
}

for (const frame of ["change", "reset"]) {
  test("Settings keeps unsent text before debounce across " + frame, {skip}, async t => {
    const page = await open(t, "settings");
    await enter(page, "Edited", frame);
    await refreshed(page, "Edited");
    await page.waitForTimeout(330);
    assert.deepEqual(await page.evaluate(() => state.calls.map(x => x.kind)), ["admin_read", "admin_read"]);
    await save(page, "save_identity", {name: "Edited"});
  });

  test("Storage keeps the later edit and cancels a waiting press across " + frame, {skip}, async t => {
    const page = await open(t, "storage");
    await page.evaluate(() => { state.hold = "admin_draft"; });
    await enter(page, "1");
    await enter(page, "15");
    await page.evaluate(type => {
      state.old = document.querySelector("form");
      state.old.requestSubmit();
      state.frame(type);
    }, frame);
    await page.waitForFunction(() => !state.old.isConnected);
    await page.evaluate(() => { state.old.requestSubmit(); state.release(); });
    await refreshed(page, "15");
    const calls = await page.evaluate(() => state.calls);
    assert.deepEqual(calls.map(x => x.kind), ["admin_read", "admin_draft", "admin_read"]);
    assert.deepEqual(JSON.parse(calls[1].values), {keep: "1"});
    await save(page, "save_retention", {keep: "15"});
  });
}

test("a second refresh during a read retains edits without reusing the interrupted version", {skip}, async t => {
  const page = await open(t, "settings");
  await page.evaluate(() => { state.hold = "admin_read"; });
  await enter(page, "Protected", "reset");
  await page.waitForFunction(() => state.release);
  await page.evaluate(() => { state.frame("change"); });
  await page.waitForFunction(() => !document.querySelector("main"));
  await page.evaluate(() => state.release());
  await refreshed(page, "Protected");
  assert.equal(await page.evaluate(() => state.calls.length), 3);
  await save(page, "save_identity", {name: "Protected"});
});

test("changed facts leave a selectable copy through further frames until dismissal", {skip}, async t => {
  const page = await open(t, "settings");
  await page.evaluate(() => { state.form.display.groups[0].detail = "Changed"; });
  await enter(page, "Protected", "change");
  const copy = page.locator("textarea[readonly]");
  assert.equal(await copy.inputValue(), "Protected");
  assert.equal(await page.locator("input").inputValue(), "Old");
  await page.evaluate(() => state.frame("reset"));
  await page.waitForFunction(() => state.calls.length === 3);
  assert.equal(await copy.inputValue(), "Protected");
  await page.getByText("Dismiss earlier edits").click();
  await page.evaluate(() => state.frame("change"));
  await page.waitForFunction(() => state.calls.length === 4);
  assert.equal(await copy.count(), 0);
});

test("an uncertain proposal is never replayed on refresh", {skip}, async t => {
  const page = await open(t, "settings");
  await page.evaluate(() => { state.hold = "admin_propose"; });
  await page.locator('[data-key="save_identity"]').click();
  await page.waitForFunction(() => state.release);
  await page.evaluate(() => state.frame("change"));
  await page.waitForFunction(() => !document.querySelector("input"));
  await page.evaluate(() => state.release());
  await refreshed(page, "Old");
  assert.deepEqual(await page.evaluate(() => state.calls.map(x => x.kind)), ["admin_read", "admin_propose", "admin_read"]);
});

test("a fresh scope with the same title never inherits pending Storage text", {skip}, async t => {
  const page = await open(t, "storage");
  await page.evaluate(() => { state.hold = "admin_draft"; });
  await enter(page, "1");
  await enter(page, "15", "reset");
  await page.waitForFunction(() => !document.querySelector("input"));
  await page.evaluate(() => { state.form.display.scope = "two"; state.release(); });
  await refreshed(page, "1");
  assert.equal(await page.evaluate(() => state.calls.some(x => x.kind === "admin_propose")), false);
});

test("a replacement Settings target clears unsent fields even if the title matches", {skip}, async t => {
  const page = await open(t, "settings");
  await page.evaluate(() => { state.form.display.scope = "other"; });
  await enter(page, "Protected", "reset");
  await refreshed(page, "Old");
  assert.equal(await page.locator("textarea").count(), 0);
});

for (const reason of ["revoked", "repeat"]) {
  test("a " + reason + " read drops edits and controls", {skip}, async t => {
    const page = await open(t, "settings");
    await page.evaluate(key => { state[key] = true; }, reason);
    await enter(page, "Protected", "change");
    await page.waitForFunction(() => state.calls.at(-1).kind === "failed");
    assert.equal(await page.locator("body").innerText(), "Use Native to continue.");
    assert.equal(await page.evaluate(() => window.__checklistPage), undefined);
  });
}

test("close during a refresh prevents a late read from restoring edits", {skip}, async t => {
  const page = await open(t, "settings");
  await page.evaluate(() => { state.hold = "admin_read"; });
  await enter(page, "Protected", "reset");
  await page.waitForFunction(() => state.release);
  await page.evaluate(() => { dispatchEvent(new Event("pagehide")); state.release(); });
  assert.equal(await page.locator("body").innerText(), "");
  assert.deepEqual(await page.evaluate(() => state.calls.map(x => x.kind)), ["admin_read", "admin_read"]);
});

for (const area of ["intake", "rounds"]) {
  test(area + " restores text only while the target still matches", {skip}, async t => {
    const page = await open(t, area);
    await enter(page, "Protected", "change");
    await refreshed(page, "Protected");
    await page.evaluate(() => {
      Object.assign(state.form.display, {target: "two", roundName: "Other"});
      state.frame("reset");
    });
    await page.waitForFunction(() => state.calls.length === 3);
    await refreshed(page, "Old");
    assert.deepEqual(await page.evaluate(() => state.calls.map(x => x.kind)), ["admin_read", "admin_read", "admin_read"]);
  });
}
