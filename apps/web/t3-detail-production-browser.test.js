/* Packaged App + DetailPane + Reader + real 44/48-decoder Wasm + MediaInspector browser regressions (CL-864 T3). */
import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {readFileSync} from "node:fs";
import http from "node:http";
import {extname, join} from "node:path";
import {after, before, test} from "node:test";
import {fileURLToPath} from "node:url";
import {projectSelector} from "./routes.js";
import {Tab, findBrowser} from "./testing/browser.js";
import {packageDirectory} from "./testing/web-core.js";

const webDir = fileURLToPath(new URL("./", import.meta.url));
const repliesDir = fileURLToPath(new URL("../../server/crates/checklist-web-core/tests/ticket-replies/", import.meta.url));
const chromeBin = findBrowser();
const pkgDir = packageDirectory();
const skip = !chromeBin ? "Chromium not found" : !pkgDir ? "Wasm package not built" : false;
const csp = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self'; connect-src 'self'; img-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";
const mime = {".js": "text/javascript; charset=utf-8", ".css": "text/css; charset=utf-8", ".html": "text/html; charset=utf-8", ".wasm": "application/wasm", ".png": "image/png"};
const sel = projectSelector("proj-demo");
const pngBytes = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAIAAAAmkwkpAAAADklEQVR4nGP4z8AARwYAJA4E/e2j0oUAAAAASUVORK5CYII=", "base64");
const pngSha = createHash("sha256").update(pngBytes).digest("hex");
const readJson = name => JSON.parse(readFileSync(`${repliesDir}${name}`, "utf8"));

const noteEnvelope = JSON.stringify({
  schema_version: 1,
  blocks: [{block_id: "m1", type: "media", fallback: "See verified page-2 capture.", attachment_ref: {attachment_id: "img-2", sha256: pngSha, representation: "original"}}],
});

const harnessScript = `
import * as core from "/checklist_web_core.js";
import {App} from "/app.js";

await core.default({module_or_path: "/checklist_web_core_bg.wasm"});
const app = new App(core, () => {});
app.adopt([{id: "proj-demo", selector: "${sel}", name: "Demo", revision: "1", archived: false, writable_actions: []}], false, false);

const wait = (label, fn, ms = 4000) => new Promise((resolve, reject) => {
  const end = performance.now() + ms;
  const tick = () => (fn() ? resolve(true) : performance.now() > end ? reject(new Error("timeout: " + label)) : setTimeout(tick, 15));
  tick();
});

async function runProductionFlow() {
  await app.detail.show({kind: "ticket", project: "proj-demo", id: "task-1", title: "CL-101"}, "ticket:1");
  document.querySelector('[data-key="segment:ticket:work"]').click();
  await wait("sub-1 loaded", () => document.getElementById("detail-body").innerText.includes("chromium-320px-layout"));
  const workBefore = {
    hasSub1Path: app.detail.paths().some(p => p.includes("/submissions/sub-1")),
    hasPlaytest: document.getElementById("detail-body").innerText.includes("Playtest"),
  };

  await fetch("/__ctrl?subMode=replace503");
  try { await app.detail.load("passive"); } catch {}
  const body503 = document.getElementById("detail-body").innerText;
  const workAfter503 = {
    staleCheckGone: !body503.includes("chromium-320px-layout"),
    stalePlaytestGone: !body503.includes("Playtest"),
    hasRetry: Boolean(document.querySelector('[data-key="work:retry"]')),
    noFalseEmpty: !body503.includes("No submission results recorded yet."),
    pathsHasSub2: app.detail.paths().some(p => p.includes("/submissions/sub-2")),
    pathsDropsSub1: !app.detail.paths().some(p => p.includes("/submissions/sub-1")),
  };

  await fetch("/__ctrl?subMode=replace200");
  document.querySelector('[data-key="work:retry"]').click();
  await wait("sub-2 loaded", () => document.getElementById("detail-body").innerText.includes("webkit-27-replacement"));
  const workAfterRetry = {
    hasSub2Check: document.getElementById("detail-body").innerText.includes("webkit-27-replacement"),
    staleStillGone: !document.getElementById("detail-body").innerText.includes("chromium-320px-layout"),
    pathsHasSub2: app.detail.paths().some(p => p.includes("/submissions/sub-2")),
  };

  document.querySelector('[data-key="segment:ticket:notes"]').click();
  await wait("note-full button", () => Boolean(document.querySelector('[data-key="note-full:msg-1"]')));
  document.querySelector('[data-key="note-full:msg-1"]').click();
  await wait("rich-media button", () => Boolean(document.querySelector('[data-key="rich-media:img-2"]')));
  document.querySelector('[data-key="source:note:msg-1"]').click();
  const noteSourcePreserved = document.getElementById("detail-body").innerText.includes(${JSON.stringify(noteEnvelope)});
  document.querySelector('[data-key="rich-media:img-2"]').click();
  await wait("MediaInspector image", () => {
    const img = document.querySelector("dialog.inspector[open] img");
    return Boolean(img && img.complete && img.naturalWidth > 0);
  });
  const img = document.querySelector("dialog.inspector[open] img");
  const inspectorWidth = img.naturalWidth;
  document.querySelector("dialog.inspector[open]").dispatchEvent(new KeyboardEvent("keydown", {key: "Escape", bubbles: true, cancelable: true}));
  const escClosedOnlyInspector = !document.querySelector("dialog.inspector[open]") && app.detail.view?.id === "task-1";

  await fetch("/__ctrl?noteMode=retracted503");
  await app.detail.load("passive");
  const card503 = document.querySelector('[data-key="note:msg-1"]').innerText;
  const reloadBtn = document.querySelector('[data-key="note-full:msg-1"]');
  const retractAfter503 = {
    showsRetracted: card503.includes("Retracted · original retained") && !card503.includes("Corrected · original retained"),
    hasReloadBtn: reloadBtn?.textContent === "Reload note",
    hasWarning: Boolean(document.querySelector('[data-key="note:msg-1"] .warning')),
    separateRowVisible: Boolean(document.querySelector('[data-key="note:msg-2"]')),
  };

  await fetch("/__ctrl?noteMode=retracted200");
  await app.detail.load("passive");
  await app.detail.load("passive");
  document.querySelector('[data-key="note-rev:msg-1"]').click();
  const card200 = document.querySelector('[data-key="note:msg-1"]').innerText;
  const retractRecovered = {
    showsRetracted: card200.includes("Retracted · original retained") && !card200.includes("Corrected · original retained"),
    bothRevisions: card200.includes("180% text and 200% zoom") && card200.includes("Withdrawn after fresh measurements."),
    reloadCleared: !document.querySelector('[data-key="note-full:msg-1"]') && !document.querySelector('[data-key="note:msg-1"] .warning'),
  };
  return {workBefore, workAfter503, workAfterRetry, noteSourcePreserved, inspectorWidth, escClosedOnlyInspector, retractAfter503, retractRecovered};
}

window.__t3Prod = {runProductionFlow};
`;

function submissionPayload(path, state) {
  if (path === `/v1/projects/${sel}/tickets/task-1/submissions`) {
    const raw = readJson("submissions.json");
    if (state.subMode !== "initial") raw.data.rows = [{...raw.data.rows[0], id: "sub-2", is_current: true}];
    return {status: 200, body: raw};
  }
  if (path === `/v1/projects/${sel}/tickets/task-1/submissions/sub-1`) return {status: 200, body: readJson("submission-detail.json")};
  if (path !== `/v1/projects/${sel}/tickets/task-1/submissions/sub-2`) return null;
  if (state.subMode === "replace503") return {status: 503, body: {error: {code: "TEMPORARY_FAILURE"}}};
  const raw = readJson("submission-detail.json");
  raw.data.item = {...raw.data.item, summary: {...raw.data.item.summary, id: "sub-2"},
    checks: [{name: "webkit-27-replacement", result: "passed", detail: "0 overflow"}], measures: [], playtest: null};
  return {status: 200, body: raw};
}

function attachmentsPayload(cursor) {
  if (cursor === "p2") {
    return {status: 200, body: {data: {schema_version: 1, project_id: "proj-demo", parent_id: "task-1", rows: [{
      id: "img-2", project_id: "proj-demo", task_id: "task-1", version: "1", sha256: pngSha,
      media_type: "image/png", display_name: "page2.png", preview_available: false, availability: "available", size: String(pngBytes.byteLength),
    }], has_more: false, next_cursor: null}}};
  }
  const page1 = readJson("ticket-attachments-more.json");
  page1.data.has_more = true; page1.data.next_cursor = "p2";
  return {status: 200, body: page1};
}

function historyPayload(state) {
  const raw = readJson("ticket-history.json");
  if (state.noteMode === "initial") return {status: 200, body: raw};
  raw.data.rows[1] = {...raw.data.rows[1], revision_state: "retracted"};
  raw.data.rows.push({...raw.data.rows[1], id: "msg-2", text_preview: "Withdrawn after fresh measurements.", rich: false, revision_state: null});
  return {status: 200, body: raw};
}

function notePayload(state, counts) {
  counts.noteReads += 1;
  if (state.noteMode === "retracted503") return {status: 503, body: {error: {code: "TEMPORARY_FAILURE"}}};
  const raw = readJson("note-detail.json");
  const extra = state.noteMode === "retracted200"
    ? {revision_state: "retracted", revisions: [...raw.data.item.revisions,
      {id: "rev-2", kind: "retraction", text: "Withdrawn after fresh measurements.", content_json: null, author: "Painter", created_at: "2026-12-26T17:45:00Z"}]} : {};
  raw.data.item = {...raw.data.item, text: "See verified page-2 capture.", content_json: noteEnvelope, content_verified: true, ...extra};
  return {status: 200, body: raw};
}

function apiPayload(url, state, counts) {
  const path = url.pathname;
  const staticRoutes = {
    [`/v1/projects/${sel}/tickets/task-1`]: "ticket-detail.json",
    [`/v1/projects/${sel}/tickets/task-1/relations`]: "ticket-relations.json",
    [`/v1/projects/${sel}/tickets/task-1/requests`]: "ticket-requests.json",
  };
  if (Object.hasOwn(staticRoutes, path)) return {status: 200, body: readJson(staticRoutes[path])};
  if (path === `/v1/projects/${sel}/history`) return historyPayload(state);
  if (path === `/v1/projects/${sel}/messages/msg-1`) return notePayload(state, counts);
  if (path === `/v1/projects/${sel}/tickets/task-1/attachments`) return attachmentsPayload(url.searchParams.get("cursor"));
  return submissionPayload(path, state);
}

function serveStatic(path, res, headers) {
  if (path === "/__t3_prod.html") {
    const html = readFileSync(join(webDir, "index.html"), "utf8").replace('src="main.js"', 'src="/__t3_prod.js"');
    return res.writeHead(200, {...headers, "Content-Type": mime[".html"]}).end(html);
  }
  if (path === "/__t3_prod.js") return res.writeHead(200, {...headers, "Content-Type": mime[".js"]}).end(harnessScript);
  if (path === "/checklist_web_core.js" || path === "/checklist_web_core_bg.wasm") {
    return res.writeHead(200, {...headers, "Content-Type": mime[extname(path)]}).end(readFileSync(join(pkgDir, path.slice(1))));
  }
  if (/^\/[A-Za-z0-9._-]+\.(js|css)$/.test(path)) {
    try { return res.writeHead(200, {...headers, "Content-Type": mime[extname(path)]}).end(readFileSync(join(webDir, path.slice(1)))); }
    catch { return res.writeHead(404, headers).end(); }
  }
  return res.writeHead(404, headers).end();
}

let srv = null, tab = null;
const state = {subMode: "initial", noteMode: "initial"}, counts = {noteReads: 0, pngReads: 0};

before(async () => {
  if (skip) return;
  const headers = {"Content-Security-Policy": csp, "Cache-Control": "no-store", "X-Content-Type-Options": "nosniff"};
  srv = http.createServer((req, res) => {
    const url = new URL(req.url, "http://127.0.0.1");
    if (url.pathname === "/__ctrl") {
      if (url.searchParams.has("subMode")) state.subMode = url.searchParams.get("subMode");
      if (url.searchParams.has("noteMode")) state.noteMode = url.searchParams.get("noteMode");
      return res.writeHead(200, headers).end("ok");
    }
    if (url.pathname === `/v1/web/projects/${sel}/tickets/task-1/attachments/img-2/original`
      && url.searchParams.get("object_version") === "1" && url.searchParams.get("sha256") === pngSha) {
      counts.pngReads += 1;
      return res.writeHead(200, {...headers, "Content-Type": "image/png"}).end(pngBytes);
    }
    const api = apiPayload(url, state, counts);
    if (api) return res.writeHead(api.status, {...headers, "Content-Type": "application/json"}).end(JSON.stringify(api.body));
    serveStatic(url.pathname, res, headers);
  });
  await new Promise(resolve => srv.listen(0, "127.0.0.1", resolve));
  tab = await Tab.open(chromeBin, {width: 1280, height: 900});
  await tab.send("Page.navigate", {url: `http://127.0.0.1:${srv.address().port}/__t3_prod.html`});
  await tab.until("production harness ready", () => Boolean(window.__t3Prod));
});
after(async () => { if (tab) await tab.close(); if (srv) srv.close(); });

test("packaged App + DetailPane + Wasm clears replaced Work 503, opens Note media and reconciles retraction", {skip}, async () => {
  const got = await tab.run(() => window.__t3Prod.runProductionFlow());
  assert.deepEqual(got, {
    workBefore: {hasSub1Path: true, hasPlaytest: true},
    workAfter503: {staleCheckGone: true, stalePlaytestGone: true, hasRetry: true, noFalseEmpty: true, pathsHasSub2: true, pathsDropsSub1: true},
    workAfterRetry: {hasSub2Check: true, staleStillGone: true, pathsHasSub2: true},
    noteSourcePreserved: true, inspectorWidth: 4, escClosedOnlyInspector: true,
    retractAfter503: {showsRetracted: true, hasReloadBtn: true, hasWarning: true, separateRowVisible: true},
    retractRecovered: {showsRetracted: true, bothRevisions: true, reloadCleared: true},
  });
  assert.equal(counts.noteReads, 3, "initial + 503 attempt + recovered read; zero redundant fetch on 2nd passive refresh");
  assert.equal(counts.pngReads, 1, "original PNG requested once for MediaInspector");
  assert.deepEqual(tab.problems, [], "zero CSP or runtime exceptions");
});
