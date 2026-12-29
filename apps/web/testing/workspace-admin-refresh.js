import assert from "node:assert/strict";
import {existsSync, readFileSync} from "node:fs";
import {homedir} from "node:os";
import {join} from "node:path";
import {after, before} from "node:test";
import {fileURLToPath, pathToFileURL} from "node:url";
import {findBrowser} from "./browser.js";

// Load the production registry, event stream, bridge, stylesheet and page. Only the desk is scripted.
const source = process.env.CHECKLIST_WEB_PACKAGE || fileURLToPath(new URL("../", import.meta.url));
const driver = process.env.PLAYWRIGHT_CORE || join(homedir(), ".local/opt/playwright-cli/node_modules/playwright-core/index.mjs");
export const skip = !existsSync(driver) && "Playwright unavailable";
let browser;
before(async () => {
  if (skip) return;
  const engines = await import(pathToFileURL(driver));
  if (process.env.ROUNDS_WEBKIT) {
    browser = await engines.webkit.launch({executablePath: process.env.ROUNDS_WEBKIT});
  } else {
    const pinned = engines.chromium.executablePath();
    browser = await engines.chromium.launch(existsSync(pinned) ? {} : {executablePath: findBrowser() ?? undefined});
  }
});
after(async () => browser?.close());

export function model(area) {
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
      const group = form.display.groups?.[0];
      const values = JSON.parse(fields.values);
      if (area === "storage") group.values = values;
      else if (area === "settings") group.fields[0].value = values.name;
      else Object.assign(form.display.fields, values);
      status = "saved";
    }
    if (kind === "admin_propose") status = "recorded";
    const replacement = state.replies?.[fields.control ?? kind];
    if (replacement) Object.assign(form, replacement);
    const snapshot = state.repeat ? state.versions.at(-1) : crypto.randomUUID();
    state.versions.push(snapshot);
    return {area, snapshot, schema: "1", payload: JSON.stringify({...form, status, message: ""})};
  }};
  await startAdmin();
}

export async function open(t, area, form = model(area)) {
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
  await page.evaluate(install, {area, form});
  await page.waitForSelector("input, textarea");
  return page;
}

export async function enter(page, value, frame) {
  await page.evaluate(({value, frame}) => {
    const input = document.querySelector("input, textarea");
    input.focus();
    input.value = value;
    input.dispatchEvent(new Event("input", {bubbles: true}));
    if (frame) state.frame(frame);
  }, {value, frame});
}

export async function refreshed(page, expected) {
  await page.waitForFunction(() => state.calls.filter(x => x.kind === "admin_read").length >= 2 &&
    document.querySelector("input, textarea"));
  assert.equal(await page.locator("input, textarea").first().inputValue(), expected);
}

export const field = (page, name) => page.locator('[data-key="' + name + '"]');
export const calls = page => page.evaluate(() => state.calls.map(call => call.control || call.kind));

export async function refresh(page, method) {
  const count = await page.evaluate(() => state.versions.length);
  if (method === "button") await field(page, "refresh").click();
  else await page.evaluate(name => name === "shell" ? window.__checklistPage.refresh() : state.frame(name), method);
  await page.waitForFunction(n => state.versions.length > n && document.querySelector("main input, main textarea, main select"), count);
}

export function rounds() {
  const display = {target: "visit", title: "Round", fields: {}, section: "group",
    items: [{ref: "items-1-0", title: "Herons", canCarry: true, canRework: true}],
    groups: [{ref: "items-1-1", title: "Birds"}], epics: [{ref: "epics-1-0", title: "Water"}],
    tickets: [{ref: "tickets-1-0", title: "Clouds"}]};
  const limits = {section: 20, mode: 12, items: 16384, group: 40, filter: 24, decision: 24, note: 8192, direction: 8192,
    successors: 4096, carry: 4096, title: 512, epic: 40, rework: 4096, ticket: 40, item: 40, query: 512};
  const drafts = {edit_round: limits, preview_group: limits, find_tickets: limits, preview_rework: limits};
  return {display, drafts, proposals: ["approve_direction", "create_successor", "link_ticket"]};
}

export function archive(values) {
  const group = {title: "Rules", editor: "edit_archive", values: {preset: "keep_originals", ...values},
    rows: [], facts: [], actions: ["save_archive"]};
  return {display: {title: "Project", scope: "same", groups: [group]},
    drafts: {edit_archive: {threshold: 19, budget: 19, unit: 5, preset: 40}}, proposals: group.actions};
}

export const mib = {threshold: "20", budget: "50", unit: "mib"};
export const bytes = {threshold: "20971520", budget: "52428801", unit: "bytes"};
