import assert from "node:assert/strict";
import {test} from "node:test";
import {readFileSync} from "node:fs";
import {join} from "node:path";
import {fileURLToPath} from "node:url";
import {AnswerServer, browser, places, projects, skip} from "./testing/answer-server.js";
import {Tab} from "./testing/browser.js";
import {field, request, useBench} from "./needs-you-bench.test.js";

const source = process.env.CHECKLIST_WEB_PACKAGE || fileURLToPath(new URL(".", import.meta.url));
const project = "project-identity";

const backup = {backup_id: "aaaaaaaa-1111-4222-8333-123456789012", manifest_sha256: "a".repeat(64),
  status: "complete", verified_at: "2026-12-29"};

function ownerBackend(commands) {
  let reservation;
  return async (req, reply) => {
    if (req.method === "PUT") {
      let bytes = 0;
      for await (const chunk of req) bytes += chunk.length;
      commands.push({url: req.url, method: "PUT", bytes, csrf: req.headers["x-checklist-csrf"]});
      return reply({data: {uploaded: true, bytes}});
    }
    let raw = "";
    for await (const chunk of req) raw += chunk;
    const body = JSON.parse(raw);
    commands.push({url: req.url, csrf: req.headers["x-checklist-csrf"], ...body});
    let result = {id: "created", revision: 1, project_id: body.project_id};
    if (req.url.endsWith("/backup_create")) result = backup;
    if (req.url.endsWith("/export_project")) result = {project: {id: body.project_id}};
    if (req.url.endsWith("task_bulk_edit")) {
      result.rows = body.args.tasks.map(({task_id}) => ({task_id, eligible: true, after_revision: 11}));
    }
    if (req.url.endsWith("/uploads")) {
      const upload_id = "22222222-2222-4222-8222-222222222222";
      const path = req.url.replace("/projects/", "/web/projects/") + "/" + upload_id;
      reservation = {...body.args, upload_id, object_version: 1, object_id: "original"};
      result = {...reservation, transfer: {path, method: "PUT", upload_token: "single-use"}};
    }
    if (req.url.endsWith("/commit")) result = {...reservation, state: "published"};
    return reply({command_id: body.command_id, proof_kind: "browser_authelia_session", status: "succeeded", result});
  };
}

// Runs inside the browser. The production adapter performs its normal handshake and serializes each command.
async function bridge(chrome) {
  const {installDesktopAdapter} = await import("./desktop-adapter.js");
  async function transport({operation, version, number, view, path, method, project_id, command_id, body}) {
    const envelope = {version, number, view};
    if (operation === "open") return {...envelope, chrome, actions: chrome === "app" ? ["*"] : [],
      start: Object.fromEntries(new URLSearchParams(location.hash.slice(1))), requests: [], capabilities: []};
    const write = operation === "command" || operation === "httpWrite";
    if (!write && operation !== "read") return envelope;
    const response = await fetch(path ?? "/v1/commands/" + method, write ? {method: "POST",
      body: JSON.stringify({project_id: project_id || undefined, command_id, args: JSON.parse(body)})} : {});
    return {...envelope, status: response.status, type: response.headers.get("Content-Type"), body: await response.text()};
  }
  await installDesktopAdapter({view: crypto.randomUUID(), transport, throwOnError: true});
}

function staticAsset(req, res, url, fallback) {
  if (url.pathname === "/checklist_web_core.js") return fallback(req, res);
  const type = url.pathname === "/" ? "text/html" : url.pathname.endsWith(".js") ? "text/javascript" : "text/css";
  return res.writeHead(200, {"Content-Type": type}).end(readFileSync(join(source, url.pathname === "/" ? "index.html" : url.pathname)));
}

function serve(server, commands, chrome) {
  const owner = ownerBackend(commands);
  const [fallback] = server.server.listeners("request");
  server.server.removeListener("request", fallback);
  server.server.on("request", async (req, res) => {
    const url = new URL(req.url, "http://example.test");
    const reply = value => res.writeHead(200, {"Content-Type": "application/json"}).end(JSON.stringify(value));
    if (chrome && url.pathname === "/main.js") {
      const boot = readFileSync(join(source, "main.js"), "utf8");
      const shell = `await (${bridge.toString()})(${JSON.stringify(chrome)});`;
      return res.writeHead(200, {"Content-Type": "text/javascript"}).end(shell + boot);
    }
    if (url.pathname === "/v1/backups/" + backup.backup_id) return reply({data: backup});
    if (url.pathname.endsWith("/settings")) return reply({data: {id: project, revision: 3, policy: {agent_rule_changes: "allowed"}}});
    if (url.pathname.startsWith("/v1/queries/")) return reply({data: queryResult(url)});
    if (["POST", "PUT"].includes(req.method)) return owner(req, reply);
    if (url.pathname === "/" || /^\/[\w-]+\.(js|css)$/.test(url.pathname)) return staticAsset(req, res, url, fallback);
    return fallback(req, res);
  });
}

function queryResult(url) {
  const round_id = url.searchParams.get("round_id");
  if (url.pathname.endsWith("media_round_header")) return {project_id: project, id: round_id, revision: 1, state: "open",
    observed_context_token: "seen", manifest: {id: "published", digest: "digest"}};
  return {project_id: project, id: "i-1", revision: 1, round_id,
    target: {id: "t-i1", manifest_id: "published", review_basis_signature: "basis", candidate_ids: ["winner"]}};
}

async function openPage(t, page, chrome) {
  const server = new AnswerServer(page);
  const sent = [];
  server.projects = projects.map(row => ({...row, writable_actions: ["*"]}));
  serve(server, sent, chrome);
  await server.open();
  t.after(() => server.close());
  const tab = await Tab.open(browser);
  t.after(() => tab.close());
  await tab.send("Page.navigate", {url: server.address + "#" + places[page]});
  if (chrome === "host") return {tab, sent};
  await tab.until("owner shell", () => Boolean(document.querySelector(".owner-controls:not([hidden])")));
  return {tab, sent};
}

async function press(tab, label) {
  await tab.until(label, name => {
    const root = document.querySelector("dialog[open]") ?? document;
    const button = [...root.querySelectorAll("button")].find(node => node.textContent === name && !node.disabled);
    if (!button) return false;
    button.click();
    return true;
  }, label);
}

async function fill(tab, fields) {
  await tab.run(input => {
    const form = document.querySelector("dialog[open] form");
    for (const [name, value] of Object.entries(input)) form.elements.namedItem(name).value = value;
    form.requestSubmit();
  }, fields);
}

async function submit(tab, fields) {
  await fill(tab, fields);
  await tab.until("confirmed receipt", () => !document.querySelector("dialog[open]"));
}

async function settings(tab, section, label, values) {
  await press(tab, "Settings");
  await press(tab, section);
  await press(tab, label);
  await submit(tab, values);
}

async function download(tab, action) {
  await press(tab, "Settings");
  await press(tab, "Storage and backups");
  await press(tab, action);
  await fill(tab, {});
  await tab.until("download link", () => Boolean(document.querySelector("dialog a[download]")));
  const result = await tab.run(async () => (await fetch(document.querySelector("dialog a[download]").href)).json());
  await press(tab, "Close");
  return result;
}

test("Chromium exports current project JSON through the desktop adapter", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets", "app");
  const data = await download(tab, "Export project");
  assert.deepEqual(data, {project: {id: project}});
  assert.equal(sent[0].url, "/v1/commands/export_project");
  assert.deepEqual(tab.problems, []);
});

test("Chromium creates tickets and groups, changes settings, syncs and backs up from the same shell", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await press(tab, "New ticket");
  await submit(tab, {title: "First ticket", epic_id: "epic", brief: "Acceptance"});
  await settings(tab, "Epics and Triages", "New Epic", {name: "Spring"});
  await settings(tab, "Epics and Triages", "New Triage", {name: "Monday"});
  await settings(tab, "Project settings", "Save settings", {rule: "owner_only"});
  await settings(tab, "Integrations", "Check project now", {});
  const saved = await download(tab, "Create backup");
  assert.equal(saved.backup_id, backup.backup_id);
  assert.equal(saved.manifest_sha256, backup.manifest_sha256);
  assert.deepEqual(sent.map(row => row.url.split("/").at(-1)), ["task_create", "epic_create", "triage_create",
    "project_settings_save", "integration_check_start", "backup_create"]);
  assert.equal(sent[0].project_id, project);
  assert.equal(sent[3].args.expected_revision, 3);
  assert.equal(sent[3].args.policy.agent_rule_changes, "owner_only");
  assert.equal(sent[5].project_id, undefined);
  assert.ok(sent.every(row => row.csrf === "A".repeat(43)));
  assert.equal(new Set(sent.map(row => row.command_id)).size, sent.length);
  await press(tab, "Settings");
  await press(tab, "Appearance and updates");
  assert.deepEqual(await tab.run(() => [...document.querySelectorAll("dialog select:last-of-type")].at(-1).options.length), 2);
  assert.deepEqual(tab.problems, []);
});

test("Chromium can undo a bulk edit using the exact applied revisions", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await tab.until("ticket rows", () => Boolean(document.querySelector("button.ticket")));
  await press(tab, "Select");
  await press(tab, "Select shown");
  await press(tab, "Tags…");
  await submit(tab, {add: "release"});
  await press(tab, "Undo…");
  await submit(tab, {});
  assert.deepEqual(sent.map(row => row.args.preview), [true, false, false]);
  assert.equal(sent[2].url, "/v1/commands/task_bulk_undo");
  assert.equal(sent[2].args.original_command_id, sent[1].command_id);
  assert.ok(sent[2].args.tasks.every(row => row.expected_revision === 11));
  assert.deepEqual(tab.problems, []);
});

test("Chromium records a decision for the selected Media item", {skip}, async t => {
  const {tab, sent} = await openPage(t, "media");
  await press(tab, "Decide selected item");
  await press(tab, "Record decision");
  await submit(tab, {disposition: "accepted"});
  assert.equal(sent[0].url, "/v1/commands/media_decide");
  assert.equal(sent[0].args.winner_id, "winner");
  assert.equal(sent[0].args.items[0].item_id, "i-1");
});

let setup;
useBench(value => { setup = value; });
test("Chromium answers in Needs You with the full owner grant", {skip}, async () => {
  const {bench, tab, state} = setup;
  await bench.open({requests: [request("first", "Preferred time", [field("q", "When?", "text")])]}, {grants: ["*"]});
  await bench.write("field:q:text", "Tomorrow");
  await bench.press("action:answer");
  await tab.until("answer", () => document.querySelector(".ask-empty")?.innerText === "Nothing needs you.");
  assert.equal(state.commands[0].args.answers[0].text, "Tomorrow");
});

test("Chromium app chrome keeps both panes and edits a displayed ticket inline and in a dialog", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets", "app");
  await tab.until("the ticket group", () => Boolean(document.querySelector('button[data-key^="triage:"]')));
  await tab.run(() => document.querySelector('button[data-key^="triage:"]').click());
  await tab.until("a displayed ticket", () => {
    const ticket = document.querySelector('button.ticket[data-key*="ticket-one"]');
    ticket?.click();
    return Boolean(ticket);
  });
  await tab.until("priority field", () => Boolean(document.querySelector('#detail select[aria-label="Priority"]')));
  const chrome = await tab.run(() => {
    const field = document.querySelector('#detail select[aria-label="Priority"]');
    field.value = "high";
    field.dispatchEvent(new Event("change", {bubbles: true}));
    return [document.documentElement.dataset.chrome, ...[".rail", ".topbar"].map(s => document.querySelector(s).checkVisibility())];
  });
  assert.deepEqual(chrome, ["app", true, true]);
  await tab.until("priority receipt", () => document.querySelector("#detail").innerText.includes("Change saved."));
  await tab.run(() => document.querySelector('[data-key="detail:more"]').click());
  await press(tab, "Edit…");
  await submit(tab, {title: "Changed title"});
  assert.deepEqual(sent.map(command => command.args.task_id), ["ticket-one", "ticket-one"]);
  assert.equal(sent[0].args.patch.priority, "high");
  assert.ok(sent.every(row => row.csrf === undefined));
  assert.equal(sent[1].args.patch.title, "Changed title");
  assert.deepEqual(tab.problems, []);
});

test("Chromium legacy host chrome leaves shell ownership with the embedder", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets", "host");
  await tab.until("legacy ticket rows", () => document.querySelector("button.ticket"));
  assert.deepEqual(await tab.run(() => [document.documentElement.dataset.chrome, document.querySelector(".topbar").checkVisibility(),
    Boolean(document.querySelector(".owner-controls"))]), ["host", false, false]);
  assert.equal(sent.length, 0);
});

test("Chromium renames a computer and stages an icon through the owner HTTP routes", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await settings(tab, "Devices and access", "Rename computer", {computer_id: "workstation", name: "Studio"});
  await press(tab, "Settings");
  await press(tab, "Project settings");
  await press(tab, "Upload icon");
  await tab.run(() => {
    const file = document.querySelector("dialog input[type=file]");
    const drop = new DataTransfer();
    drop.items.add(new File(["abc"], "icon.png", {type: "image/png"}));
    file.files = drop.files;
  });
  await submit(tab, {});
  assert.equal(sent[0].url, "/v1/auth/computers/workstation/rename");
  assert.deepEqual(sent[0].args, {name: "Studio"});
  assert.equal(sent[1].args.kind, "project_icon");
  assert.deepEqual([sent[2].method, sent[2].bytes], ["PUT", 3]);
  assert.match(sent[3].url, /\/commit$/);
  assert.equal(sent[4].url, "/v1/commands/project_icon_import");
  assert.equal(sent[4].args.staged_upload, sent[2].url.split("/").at(-1));
  assert.ok(sent.every(row => row.csrf === "A".repeat(43)));
  assert.deepEqual(tab.problems, []);
});

test("Chromium quick capture accepts picker, pasted and dropped files and allows removal before creation", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await press(tab, "New ticket");
  await tab.run(() => {
    const form = document.querySelector("form[data-owner=task_create]");
    const picker = form.querySelector("input[type=file]");
    const transfer = name => {
      const data = new DataTransfer();
      data.items.add(new File([name], name));
      return data;
    };
    picker.files = transfer("picker.txt").files;
    picker.dispatchEvent(new Event("change"));
    const paste = transfer("paste.png");
    paste.items.add(new File(["ignored"], "ignored.txt"));
    form.querySelector("textarea").dispatchEvent(new ClipboardEvent("paste", {clipboardData: paste, bubbles: true}));
    form.dispatchEvent(new DragEvent("drop", {dataTransfer: transfer("drop.txt")}));
    form.querySelector('[aria-label="Remove ignored.txt"]').click();
  });
  assert.equal(sent.length, 0);
  await submit(tab, {title: "Capture", epic_id: "e"});
  assert.equal(sent[0].url, "/v1/commands/task_create");
  const attached = sent.filter(row => row.url.endsWith("attachment_add"));
  assert.deepEqual(attached.map(row => row.args.name), ["picker.txt", "paste.png", "drop.txt"]);
  assert.ok(attached.every(row => row.args.task_id === "created"));
  assert.equal(sent.filter(row => row.method === "PUT").length, 3);
  assert.deepEqual(tab.problems, []);
});
