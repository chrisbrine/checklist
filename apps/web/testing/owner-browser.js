import {readFileSync} from "node:fs";
import {join} from "node:path";
import {fileURLToPath} from "node:url";
import {AnswerServer, browser, places, projects, skip} from "./answer-server.js";
import {Tab} from "./browser.js";
import {mediaFixture, project} from "./owner-media-fixture.js";

const source = process.env.CHECKLIST_WEB_PACKAGE || fileURLToPath(new URL("../", import.meta.url));
export {skip, project};

export const backup = {backup_id: "aaaaaaaa-1111-4222-8333-123456789012", manifest_sha256: "a".repeat(64),
  status: "complete", verified_at: "2026-12-29"};

function ownerBackend(commands, media, proof_kind) {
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
    let result = media.command(req.url.split("/").at(-1), body.args) ?? {id: "created", revision: 1, project_id: body.project_id};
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
    return reply({command_id: body.command_id, proof_kind, status: "succeeded", result});
  };
}

// Runs inside the browser. The production adapter performs its normal handshake and serializes each command.
async function bridge({chrome, actions, readOnly}) {
  const {installDesktopAdapter} = await import("./desktop-adapter.js");
  async function transport({operation, version, number, view, path, method, project_id, command_id, body}) {
    const envelope = {version, number, view};
    if (operation === "open") return {...envelope, chrome, actions,
      start: Object.fromEntries(new URLSearchParams(location.hash.slice(1))), requests: [], capabilities: []};
    const write = operation === "command" || operation === "httpWrite";
    if (!write && operation !== "read") return envelope;
    const response = await fetch(path ?? "/v1/commands/" + method, write ? {method: "POST",
      body: JSON.stringify({project_id: project_id || undefined, command_id, args: JSON.parse(body)})} : {});
    return {...envelope, status: response.status, type: response.headers.get("Content-Type"), body: await response.text()};
  }
  await installDesktopAdapter({view: crypto.randomUUID(), transport, readOnly, throwOnError: true});
}

function staticAsset(req, res, url, fallback) {
  if (url.pathname === "/checklist_web_core.js") return fallback(req, res);
  const type = url.pathname === "/" ? "text/html" : url.pathname.endsWith(".js") ? "text/javascript" : "text/css";
  return res.writeHead(200, {"Content-Type": type}).end(readFileSync(join(source, url.pathname === "/" ? "index.html" : url.pathname)));
}

function serve(server, commands, desktop, media) {
  const owner = ownerBackend(commands, media, desktop ? "owner_device" : "browser_authelia_session");
  const [fallback] = server.server.listeners("request");
  server.server.removeListener("request", fallback);
  server.server.on("request", async (req, res) => {
    const url = new URL(req.url, "http://example.test");
    const reply = value => res.writeHead(200, {"Content-Type": "application/json"}).end(JSON.stringify(value));
    if (desktop && url.pathname === "/main.js") {
      const boot = readFileSync(join(source, "main.js"), "utf8");
      const shell = `await (${bridge.toString()})(${JSON.stringify(desktop)});`;
      return res.writeHead(200, {"Content-Type": "text/javascript"}).end(shell + boot);
    }
    if (url.pathname === "/v1/backups/" + backup.backup_id) return reply({data: backup});
    if (url.pathname.endsWith("/epics")) return reply({data: media.page()});
    if (url.pathname.endsWith("/settings")) {
      const row = server.projects.find(item => url.pathname === "/v1/projects/" + item.selector + "/settings");
      return reply({data: {id: row?.id ?? project, revision: 3, policy: {agent_rule_changes: "allowed"}}});
    }
    if (url.pathname.startsWith("/v1/queries/")) return reply({data: media.readOwner(url.pathname.split("/").at(-1), url.searchParams)});
    if (["POST", "PUT"].includes(req.method)) return owner(req, reply);
    if (url.pathname === "/" || /^\/[\w-]+\.(js|css)$/.test(url.pathname)) return staticAsset(req, res, url, fallback);
    return fallback(req, res);
  });
}

export async function openPage(t, page, chrome, {readOnly = false, actions = ["*"], route = places[page], beforeBoot} = {}) {
  const server = new AnswerServer(page);
  const sent = [];
  server.projects = projects.map(row => ({...row, writable_actions: ["*"]}));
  const media = mediaFixture();
  serve(server, sent, chrome && {chrome, readOnly, actions}, media);
  await server.open();
  t.after(() => server.close());
  const tab = await Tab.open(browser);
  t.after(() => tab.close());
  if (beforeBoot) await tab.send("Page.addScriptToEvaluateOnNewDocument", {source: `(${beforeBoot})();`});
  await tab.send("Page.navigate", {url: server.address + "#" + route});
  await tab.until("workspace", () => document.documentElement?.dataset.workspace === "embedded" ||
    Boolean(document.querySelector(".owner-controls:not([hidden])")));
  return {tab, sent, media, server};
}

export async function press(tab, label) {
  await tab.until(label, name => {
    const root = document.querySelector("dialog[open]") ?? document;
    const button = [...root.querySelectorAll("button")].find(node => node.textContent === name && !node.disabled);
    if (!button) return false;
    button.click();
    return true;
  }, label);
}

export async function fill(tab, fields) {
  await tab.run(input => {
    const form = document.querySelector("dialog[open] form");
    for (const [name, value] of Object.entries(input)) {
      const field = form.elements.namedItem(name);
      if (typeof value === "boolean") field.checked = value;
      else field.value = value;
    }
    form.requestSubmit();
  }, fields);
}

export async function submit(tab, fields) {
  await fill(tab, fields);
  await tab.until("confirmed receipt", () => !document.querySelector("dialog[open]"));
}

export async function clickWhenReady(tab, selector) {
  await tab.until(selector, key => {
    const node = document.querySelector(key);
    node?.click();
    return Boolean(node);
  }, selector);
}

export async function openTicket(t, criteria) {
  const session = await openPage(t, "tickets");
  session.media.values.task_context = {project_id: project, task: {project_id: project, id: "ticket-one", revision: 1, acceptance: criteria ?? []}};
  if (criteria) {
    await session.tab.run(rows => {
      const original = window.fetch;
      window.fetch = async (path, init) => {
        const response = await original(path, init);
        if (!new URL(path, location.href).pathname.endsWith("/tickets/ticket-one")) return response;
        const page = await response.json();
        page.data.item.acceptance = rows;
        return Response.json(page);
      };
    }, criteria.map(({id, text}) => ({id, text})));
  }
  await clickWhenReady(session.tab, 'button[data-key^="triage:"]');
  await clickWhenReady(session.tab, 'button.ticket[data-key*="ticket-one"]');
  await session.tab.until("detail", () => !!document.querySelector('[data-key="detail:more"]'));
  return session;
}
