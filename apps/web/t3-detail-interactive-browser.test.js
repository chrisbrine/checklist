/* Real Chromium interactive DetailPane, Work refresh/paging/error, multi-page media, Desktop Copy & UTF-8 inspector regressions (CL-864 T3). */
import {after, before, test} from "node:test";
import assert from "node:assert/strict";
import http from "node:http";
import {readFileSync} from "node:fs";
import {extname, join} from "node:path";
import {fileURLToPath} from "node:url";
import {findBrowser, Tab} from "./testing/browser.js";

const webDir = fileURLToPath(new URL("./", import.meta.url));
const chromeBin = findBrowser();
const skip = chromeBin ? false : "Chromium not found in ~/.cache/ms-playwright";
const strictHeaders = {
  "Content-Security-Policy": "default-src 'self'; script-src 'self'; style-src 'self'; img-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'",
  "Cache-Control": "no-store",
  "X-Content-Type-Options": "nosniff",
};

const pageMarkup = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>T3 Interactive</title><link rel="stylesheet" href="/tokens.css"><link rel="stylesheet" href="/style.css"><link rel="stylesheet" href="/detail.css"><link rel="stylesheet" href="/rich.css"><script type="module" src="/__t3_interactive.js"></script></head><body><p id="announcer" class="visually-hidden" role="status" aria-live="polite"></p><div id="shell" class="shell" data-view="detail"><main id="main" class="pane list-pane"><h1 id="main-heading">Tickets</h1><div id="list"></div></main><aside id="detail" class="pane detail-pane" aria-labelledby="detail-heading"><div class="pane-head"><button id="back" class="back" type="button">Back</button><h2 id="detail-heading" tabindex="-1">Details</h2></div><div id="detail-body"></div></aside></div></body></html>`;

const probeScript = `
import {DetailPane} from "/detail-pane.js";
import {TextFileInspector} from "/detail-view.js";
import {TemporaryReadFailure} from "/read.js";
import {renderRichText} from "/rich-draw.js";
import {projectSelector} from "/routes.js";

const now = "2026-12-26T18:00:00Z", sel = projectSelector("proj-demo"), page2Sha = "d".repeat(64);
const baseSummary = (id, key) => ({
  id, project_id: "proj-demo", key, title: "Title " + key, revision: "5", status_name: "In progress", status_category: "active",
  readiness: "ready", priority: "high", kind: "work", epic_id: "epic-1", triage_id: "triage-1",
  actual_assignee: "Painter", planned_assignee: "Painter", tags: [], archived: false, updated_at: now, created_at: now, file_count: "2",
});
const detailOf = (id, key) => ({
  summary: baseSummary(id, key), brief: "Brief markdown for " + key, acceptance: [{id: "acc-1", text: "Acceptance criterion " + key}],
  evidence: {manifest_id: "sub-1", sha256: "a".repeat(64), acceptance_revision: "3"},
  step: {as_of: now, known: ["owner_requests","life","canonical","closed_as","readiness","has_brief"], owner_requests: "0", life: "open", canonical: null, closed_as: null, readiness: "draft", has_brief: true},
});
const reviewRows = [
  {kind: "gate", id: "gate-1", project_id: "proj-demo", task_id: "t-a", revision: "2", gate: "review", manifest_id: "sub-1",
    sha256: "a".repeat(64), state: "decided", verdict: "reject", reviewer: "Auditor", rationale: "Narrow overlap.", report: "Checked both.", decided_at: now},
  {kind: "finding", id: "finding-1", project_id: "proj-demo", task_id: "t-a", revision: "2", gate: "review", request_id: "gate-1",
    parent_gate: {id: "gate-1", project_id: "proj-demo", task_id: "t-a", gate: "review", manifest_id: "sub-1", sha256: "a".repeat(64)},
    manifest_id: "sub-1", sha256: "a".repeat(64), severity: "high", disposition: "waived", text: "Wraps at 180%.", resolution: "Deferred.", waived_reason: "OK."},
];
const sub1 = {summary: {id: "sub-1", project_id: "proj-demo", task_id: "t-a", is_current: true, kind: "files", author: "Painter", created_at: now, file_count: "2", check_count: "1", has_playtest: false},
  checks: [{name: "chromium-320px-layout", result: "passed", detail: "0 overflow"}], measures: [], files: [], sources: [], facts: []};
const sub2 = {summary: {...sub1.summary, id: "sub-2"}, checks: [{name: "webkit-27-replacement", result: "passed", detail: "0 overflow"}], measures: [], files: [], sources: [], facts: []};
const noteEnv = JSON.stringify({schema_version: 1, blocks: [{block_id: "m1", type: "media", fallback: "Shot", attachment_ref: {attachment_id: "att-img", sha256: page2Sha, representation: "original"}}]});

async function runPaneChecks() {
  const navLog = [], mediaOpened = [], detailMap = {"t-a": detailOf("t-a", "CL-A"), "t-b": detailOf("t-b", "CL-B"), "t-c": detailOf("t-c", "CL-C")};
  let subMode = "paged", sub2Fail = true;
  const app = {
    state: {projects: [{id: "proj-demo", selector: sel}], surface: "project", project: "proj-demo", selected: null, inbox: {status: "open", project: "", text: ""}},
    main: {singleKeyShortcuts: true, filterPop: {isOpen: false}, viewPop: {isOpen: false}, selection: {active: false}, render: () => {}},
    inspector: {open: false, close() { this.open = false; }}, facetName: () => "Shared Web",
    media: () => ({selector: sel, shelf: {image: () => null}, open: items => mediaOpened.push(items[0].sha256)}),
    go: nav => { navLog.push({nav, inbox: {...app.state.inbox}}); pane.clear(); }, run: (_, fn) => fn(new AbortController().signal),
    reader: {
      json: async (p, dec) => {
        const id = p.split("/tickets/")[1]?.split("/")[0]?.split("?")[0];
        if (dec === "decodeTicketDetail") return {data: {item: detailMap[id] ?? detailMap["t-a"]}};
        if (dec === "decodeTicketRequests") return {data: {rows: [{id: "req-0", project_id: "proj-demo", task_id: "t-a", title: "Approve contrast", status: "answered"}]}};
        if (dec === "decodeNoteDetail") return {data: {item: {id: "msg-1", project_id: "proj-demo", parent: "ticket", parent_id: "t-a", author: "Painter", origin: "agent", created_at: now, text: "Shot", content_json: noteEnv, content_verified: true, is_own: false, revisions: [], more_revisions: false, related: [], files: []}}};
        if (dec === "decodeSubmissionDetail") {
          if (p.includes("/submissions/sub-2")) { if (sub2Fail) throw new TemporaryReadFailure(); return {data: {item: sub2}}; }
          return {data: {item: sub1}};
        }
        return {data: {rows: []}};
      },
      page: async (build, cur, dec) => {
        if (dec === "decodeTicketHistory") return {data: {rows: [{id: "msg-1", project_id: "proj-demo", task_id: "t-a", kind: "message", event: "note", actor: "Painter", origin: "agent", occurred_at: now, text_preview: "Shot", truncated: false, rich: true, delivery_state: "saved_for_pickup"}], has_more: false, next_cursor: null}, reset: false};
        if (dec === "decodeTicketAttachments") {
          return {data: cur === "att-p2"
            ? {rows: [{id: "att-img", project_id: "proj-demo", task_id: "t-a", version: "1", sha256: page2Sha, media_type: "image/png", display_name: "shot.png", preview_available: false, availability: "available", size: "64"}], has_more: false, next_cursor: null}
            : {rows: [
              {id: "att-1", project_id: "proj-demo", task_id: "t-a", version: "1", sha256: "b".repeat(64), media_type: "text/plain", display_name: "notes.txt", preview_available: false, availability: "available", size: "12"},
              {id: "att-miss", project_id: "proj-demo", task_id: "t-a", version: "1", sha256: "c".repeat(64), media_type: "text/plain", display_name: "missing.txt", preview_available: false, availability: "missing", size: "12"},
            ], has_more: true, next_cursor: "att-p2"}, reset: false};
        }
        if (dec === "decodeSubmissions") {
          if (subMode === "error") throw new TemporaryReadFailure();
          if (subMode === "empty") return {data: {rows: [], has_more: false, next_cursor: null}, reset: false};
          if (subMode === "replace") return {data: {rows: [sub2.summary], has_more: false, next_cursor: null}, reset: false};
          return {data: cur === "sub-p2"
            ? {rows: [{id: "sub-0", project_id: "proj-demo", task_id: "t-a", is_current: false, kind: "decision", author: "Painter", created_at: now, file_count: "0", check_count: "1", has_playtest: false}], has_more: false, next_cursor: null}
            : {rows: [sub1.summary], has_more: true, next_cursor: "sub-p2"}, reset: false};
        }
        if (dec === "decodeTicketReview") return {data: {rows: reviewRows, has_more: false, next_cursor: null}, reset: false};
        return {data: {rows: [], has_more: false, next_cursor: null}, reset: false};
      },
    },
  };
  const pane = new DetailPane(app);
  let winEscapes = 0;
  const onWinKey = e => { if (e.key === "Escape") { winEscapes += 1; pane.close(); } };
  window.addEventListener("keydown", onWinKey);
  try {
    await pane.show({kind: "ticket", project: "proj-demo", id: "t-a", title: "CL-A"}, "k:a");
    await pane.openRelated({project_id: "proj-demo", id: "t-b", key: "CL-B", title: "CL-B"});
    await pane.openRelated({project_id: "proj-demo", id: "t-c", key: "CL-C", title: "CL-C"});
    await pane.back(); const back1 = pane.view?.id, canBack1 = pane.canBack;
    await pane.back(); const back2 = pane.view?.id;

    pane.flags.menu = true; pane.repaint();
    document.getElementById("detail-body").dispatchEvent(new KeyboardEvent("keydown", {key: "Escape", bubbles: true, cancelable: true}));
    const escapeSingleLayer = !pane.flags.menu && pane.view?.id === "t-a" && winEscapes === 0;
    app.main.singleKeyShortcuts = false;
    document.getElementById("detail-body").dispatchEvent(new KeyboardEvent("keydown", {key: "3", bubbles: true, cancelable: true}));
    const singleKeyOffOk = pane.segmentState.activeFor("ticket") === "ticket";
    app.main.singleKeyShortcuts = true;

    const tabs = [...document.querySelectorAll('#detail-body [role="tab"]')];
    const panelsOk = tabs.length === 4 && tabs.every(t => document.getElementById(t.getAttribute("aria-controls"))?.getAttribute("role") === "tabpanel");
    tabs[0].focus(); tabs[0].dispatchEvent(new KeyboardEvent("keydown", {key: "ArrowRight", bubbles: true, cancelable: true}));
    const focusAfterArrow = document.activeElement?.dataset?.key;

    pane.selectSegment("ticket");
    document.querySelector('[data-key="source:acceptance:acc-1"]').click();
    const browserAccCopy = Boolean(document.querySelector('[data-key="source:acceptance:acc-1:copy"]'));
    pane.selectSegment("notes");
    await new Promise(r => setTimeout(r, 30));
    document.querySelector('[data-key="note-full:msg-1"]').click();
    await new Promise(r => setTimeout(r, 30));
    document.querySelector('[data-key="source:note:msg-1"]').click();
    const noteSourceOk = document.getElementById("detail-body").innerText.includes(noteEnv);
    document.querySelector('[data-key="rich-media:att-img"]').click();
    await new Promise(r => setTimeout(r, 30));
    const page2MediaOpened = noteSourceOk && mediaOpened[0] === page2Sha;

    pane.segmentState.restore("ticket", "files");
    await pane.show({kind: "ticket", project: "proj-demo", id: "t-a", title: "CL-A"}, "k:a");
    const fTxt = document.getElementById("detail-body").innerText;
    const filesOk = fTxt.includes("notes.txt") && !fTxt.includes("No files linked.") && Boolean(document.querySelector('[data-key="more:attachments"]')) && !document.querySelector('[data-key="text:att-miss"]');

    pane.segmentState.restore("ticket", "work");
    await pane.show({kind: "ticket", project: "proj-demo", id: "t-a", title: "CL-A"}, "k:a");
    const workPathsOk = pane.paths().some(p => p.includes("/submissions?")) && pane.paths().some(p => p.includes("/submissions/sub-1"));
    const workLoadMoreOk = Boolean(document.querySelector('[data-key="more:submissions"]'));
    document.querySelector('[data-key="more:submissions"]').click();
    await new Promise(r => setTimeout(r, 20));
    const workPagedCount = pane.extras.submissions?.rows?.length ?? 0;
    subMode = "replace";
    try { await pane.load("passive"); } catch {}
    const repTxt = document.getElementById("detail-body").innerText;
    const workReplaceCleared = !repTxt.includes("chromium-320px-layout") && pane.paths().some(p => p.includes("/submissions/sub-2"))
      && !pane.paths().some(p => p.includes("/submissions/sub-1")) && Boolean(document.querySelector('[data-key="work:retry"]'));
    sub2Fail = false;
    document.querySelector('[data-key="work:retry"]').click();
    await new Promise(r => setTimeout(r, 30));
    const workRetryOk = document.getElementById("detail-body").innerText.includes("webkit-27-replacement");
    subMode = "empty"; await pane.load("passive");
    const workClearedEmpty = workReplaceCleared && workRetryOk && !document.getElementById("detail-body").innerText.includes("webkit-27-replacement");
    subMode = "error";
    try { await pane.load("passive"); } catch {}
    const errBody = document.getElementById("detail-body").innerText;
    const workErrorRetry = !errBody.includes("No submission results recorded yet.") && Boolean(document.querySelector('[data-key="work:retry"]'));

    // Work now reads the review with the other panels on entry.
    const revText = document.getElementById("detail-body").innerText;
    const reviewClean = revText.includes("Auditor") && !/\\bsub-1\\b|aaaaaaaaaaaa|Revision/i.test(revText);
    document.querySelector('#detail-body [data-key^="work:gate-verify:"]').click();
    const reviewRevealed = /sub-1/.test(document.getElementById("detail-body").innerText);

    pane.selectSegment("ticket"); document.querySelector('[data-key="req:req-0"]').click();
    const reqNavOk = navLog.at(-1)?.inbox?.status === "answered" && pane.view?.kind === "request" && pane.view?.id === "req-0";

    const copied = [], swiftUrl = "https://en.wikipedia.org/wiki/Swift_(programming_language)";
    renderRichText("Read [Swift](" + swiftUrl + ").", {onCopyUrl: u => copied.push(u)}).querySelector(".rich-copy-url").click();
    const boundaryBlocked = ["é", "+", "-", "."].every(ch => !renderRichText(ch + "https://example.com/foo", {onCopyUrl: () => {}}).querySelector(".rich-copy-url"));

    const prefix = new Uint8Array(131_071).fill(0x61), kanji = new TextEncoder().encode("文"), bytes = new Uint8Array(prefix.length + kanji.length);
    bytes.set(prefix, 0); bytes.set(kanji, prefix.length);
    const hex = [...new Uint8Array(await crypto.subtle.digest("SHA-256", bytes))].map(b => b.toString(16).padStart(2, "0")).join("");
    const insp = new TextFileInspector();
    insp.show({label: "big.md", path: "/big.md", sha256: hex, size: bytes.byteLength, textKind: "markdown"}, null, {fetcher: async () => new Response(bytes, {status: 200})});
    for (let i = 0; i < 40 && document.querySelector("dialog.inspector")?.textContent?.includes("Verifying"); i += 1) await new Promise(r => setTimeout(r, 10));
    const utf8Ok = (document.querySelector("dialog.inspector")?.innerText ?? "").includes("Showing first 128 KiB") && !document.querySelector("dialog.inspector .warning");
    insp.close();

    return {back1, canBack1, back2, escapeSingleLayer, singleKeyOffOk, panelsOk, focusAfterArrow, browserAccCopy, page2MediaOpened,
      filesOk, workPathsOk, workLoadMoreOk, workPagedCount, workClearedEmpty, workErrorRetry, reviewClean, reviewRevealed, reqNavOk,
      swiftCopied: copied[0], boundaryBlocked, utf8Ok};
  } finally { window.removeEventListener("keydown", onWinKey); pane.clear(); }
}

window.__t3Interactive = {runPaneChecks};
`;

const mime = {".js": "text/javascript; charset=utf-8", ".css": "text/css; charset=utf-8", ".html": "text/html; charset=utf-8"};
let srv = null, tab = null;
before(async () => {
  if (skip) return;
  srv = http.createServer((req, res) => {
    const p = new URL(req.url, "http://127.0.0.1").pathname;
    if (p === "/__t3_interactive.html") return res.writeHead(200, {...strictHeaders, "Content-Type": mime[".html"]}).end(pageMarkup);
    if (p === "/__t3_interactive.js") return res.writeHead(200, {...strictHeaders, "Content-Type": mime[".js"]}).end(probeScript);
    if (!/^\/[A-Za-z0-9._-]+\.(js|css)$/.test(p)) return res.writeHead(404, strictHeaders).end();
    try { res.writeHead(200, {...strictHeaders, "Content-Type": mime[extname(p)]}).end(readFileSync(join(webDir, p.slice(1)))); }
    catch { res.writeHead(404, strictHeaders).end(); }
  });
  await new Promise(resolve => srv.listen(0, "127.0.0.1", resolve));
  tab = await Tab.open(chromeBin, {width: 1280, height: 900});
  await tab.send("Page.navigate", {url: `http://127.0.0.1:${srv.address().port}/__t3_interactive.html`});
  await tab.until("t3 interactive ready", () => Boolean(window.__t3Interactive));
});
after(async () => { if (tab) await tab.close(); if (srv) srv.close(); });

test("all interactive DetailPane, Work refresh/paging/error, page-2 media and UTF-8 regressions pass in Chromium", {skip}, async () => {
  const got = await tab.run(() => window.__t3Interactive.runPaneChecks());
  assert.deepEqual(got, {
    back1: "t-b", canBack1: true, back2: "t-a", escapeSingleLayer: true, singleKeyOffOk: true,
    panelsOk: true, focusAfterArrow: "segment:ticket:notes", browserAccCopy: true, page2MediaOpened: true,
    filesOk: true, workPathsOk: true, workLoadMoreOk: true, workPagedCount: 2, workClearedEmpty: true, workErrorRetry: true,
    reviewClean: true, reviewRevealed: true, reqNavOk: true,
    swiftCopied: "https://en.wikipedia.org/wiki/Swift_(programming_language)", boundaryBlocked: true, utf8Ok: true,
  });
  assert.deepEqual(tab.problems, [], "zero CSP or runtime exceptions");
});
