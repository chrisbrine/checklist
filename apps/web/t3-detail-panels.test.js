/* Files, Work (refresh/empty-clear/error+Retry/Load more), Requests, Review metadata, Tabpanels & NoteDetail F12 tests (CL-864 T3). */
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {fileURLToPath} from "node:url";
import {installDom} from "./testing/fake-dom.js";
import {loadWebCore} from "./testing/web-core.js";

installDom();
const {openRequestInInbox} = await import("./detail-links.js");
const {DetailPane} = await import("./detail-pane.js");
const {renderTicketDetail} = await import("./detail-ticket.js");
const {reviewRows} = await import("./detail-view.js");
const {TemporaryReadFailure} = await import("./read.js");
const {projectSelector} = await import("./routes.js");
const {writeTicketsPlace} = await import("./ticket-intents.js");

const {core, skip} = await loadWebCore();
const repliesDir = fileURLToPath(new URL("../../server/crates/checklist-web-core/tests/ticket-replies/", import.meta.url));
const readRaw = name => readFileSync(`${repliesDir}${name}`, "utf8");
const readReply = name => JSON.parse(readRaw(name)).data;
const selector = projectSelector("proj-demo");
const byKey = (root, key) => root.querySelectorAll("BUTTON").find(b => b.dataset?.key === key) ?? null;

const flush = () => new Promise(r => setTimeout(r, 15));

function makePanelReader({attachmentsPages, submissionsPages, submissionDetails = {}, requests, earlier, historyPage, noteDetails = {}}, reads) {
  const resolveOrThrow = (val, arg, fallback) => {
    const out = typeof val === "function" ? val(arg) : (val ?? fallback);
    if (out instanceof Error) throw out;
    return out;
  };
  return {
    json: async (path, decoder) => {
      reads.push({path, decoder});
      if (decoder === "decodeTicketDetail") return {data: readReply("ticket-detail.json")};
      if (decoder === "decodeTicketRequests") return {data: requests ?? {rows: []}};
      if (decoder === "decodeEarlierFiles") return {data: earlier ?? {rows: []}};
      if (decoder === "decodeNoteDetail") {
        const msgId = path.split("/messages/")[1]?.split("?")[0];
        return {data: resolveOrThrow(typeof noteDetails === "function" ? noteDetails : noteDetails[msgId], msgId, readReply("note-detail.json"))};
      }
      if (decoder === "decodeSubmissionDetail") {
        const subId = path.split("/submissions/")[1]?.split("?")[0];
        return {data: resolveOrThrow(typeof submissionDetails === "function" ? submissionDetails : submissionDetails[subId], subId, readReply("submission-detail.json"))};
      }
      return {data: {rows: []}};
    },
    page: async (build, cursor, decoder) => {
      reads.push({path: build(cursor), decoder});
      if (decoder === "decodeTicketAttachments") return {data: resolveOrThrow(attachmentsPages, cursor, readReply("ticket-attachments-more.json")), reset: false};
      if (decoder === "decodeSubmissions") return {data: resolveOrThrow(submissionsPages, cursor, readReply("submissions.json")), reset: false};
      if (decoder === "decodeTicketHistory") return {data: resolveOrThrow(historyPage, cursor, readReply("ticket-history.json")), reset: false};
      return {data: {rows: [], has_more: false, next_cursor: null}, reset: false};
    },
  };
}

function createPanelRig(opts = {}) {
  const navCalls = [], openedMedia = [], failed = [], reads = [], prevHost = globalThis.window?.__checklistHost;
  if (opts.place !== undefined || opts.desktopHost) {
    globalThis.window.__checklistHost = opts.desktopHost ?? {version: 1, capabilities: ["place"], place: opts.place, request: () => ({})};
  }
  const app = {
    state: {projects: [{id: "proj-demo", selector}], surface: "project", project: "proj-demo", selected: null, inbox: {status: "open", project: "", text: ""}},
    main: {singleKeyShortcuts: true, filterPop: {isOpen: false}, viewPop: {isOpen: false}, selection: {active: false}, render: () => {}},
    inspector: {open: false, close() { this.open = false; }}, onFailed: err => failed.push(err), facetName: () => "Shared Web",
    media: () => ({selector, shelf: {image: () => null}, open: (items, idx, trig, mode) => openedMedia.push({items, idx, trig, mode})}),
    go: nav => { navCalls.push({nav, inbox: {...app.state.inbox}}); pane.clear(); }, run: (_, fn) => fn(new AbortController().signal),
    reader: makePanelReader(opts, reads),
  };
  const pane = new DetailPane(app);
  if (opts.place !== undefined || opts.desktopHost) globalThis.window.__checklistHost = prevHost;
  return {pane, app, navCalls, openedMedia, failed, reads};
}

test("restored Files loads attachments, surfaces errors/Load more and removes Inspect on missing files (F03)", async () => {
  const {pane, reads} = createPanelRig({
    place: writeTicketsPlace({project: "proj-demo", segment: "files"}),
    attachmentsPages: {
      rows: [
        ...readReply("ticket-attachments-more.json").rows,
        {id: "att-miss", project_id: "proj-demo", task_id: "task-1", version: "1", sha256: "c".repeat(64),
          media_type: "text/plain", display_name: "gone.txt", preview_available: false, availability: "missing", size: "120"},
      ],
      has_more: true, next_cursor: "att-page-2",
    },
    earlier: readReply("earlier-files.json"),
  });
  await pane.show({kind: "ticket", project: "proj-demo", id: "task-1", title: "CL-101"}, "ticket:1");
  assert.ok(reads.some(c => c.decoder === "decodeTicketAttachments"));
  assert.ok(pane.paths().some(p => p.includes("/attachments")));
  const body = globalThis.document.getElementById("detail-body");
  assert.match(body.textContent, /layout-check\.txt/);
  assert.doesNotMatch(body.textContent, /No files linked\./);
  assert.ok(byKey(body, "more:attachments"));
  assert.ok(byKey(body, "text:att-1"));
  assert.equal(byKey(body, "text:att-miss"), null);
  reads.length = 0;
  await pane.load("passive");
  assert.ok(reads.some(c => c.decoder === "decodeTicketAttachments"));
  const errText = renderTicketDetail(readReply("ticket-detail.json").item, {
    segment: "files", onSegment: () => {},
    state: new Map([["attachments", {rows: [], next: null, status: "error", error: "Temporary failure"}]]),
  }).map(n => n.textContent).join("\n");
  assert.match(errText, /Temporary failure/);
  assert.doesNotMatch(errText, /No files linked\./);
});

test("Work clears replaced submission checks on detail 503, tracks new ID, clears empty and pages Load more", {skip}, async () => {
  const scope = JSON.stringify({project_id: "proj-demo", parent_id: "task-1"});
  const rawSubs = JSON.parse(readRaw("submissions.json")), rawDetail = JSON.parse(readRaw("submission-detail.json"));
  const sub2Summary = {...rawSubs.data.rows[0], id: "sub-2", is_current: true};
  const decodeSubs = (rows, next) => JSON.parse(core.decodeSubmissions(JSON.stringify({data: {...rawSubs.data, rows, has_more: Boolean(next), next_cursor: next}}), scope));
  const sub1Detail = JSON.parse(core.decodeSubmissionDetail(readRaw("submission-detail.json"), JSON.stringify({project_id: "proj-demo", parent_id: "task-1", object_id: "sub-1"})));
  const sub2Detail = JSON.parse(core.decodeSubmissionDetail(JSON.stringify({data: {...rawDetail.data, item: {...rawDetail.data.item, summary: sub2Summary,
    checks: [{name: "webkit-27-replacement", result: "passed", detail: "0 overflow"}], measures: [], playtest: null}}}),
  JSON.stringify({project_id: "proj-demo", parent_id: "task-1", object_id: "sub-2"})));

  let mode = "paged", sub2Fail = true;
  const {pane, failed} = createPanelRig({
    place: writeTicketsPlace({project: "proj-demo", segment: "work"}),
    submissionsPages: cursor => (mode === "error" ? new TemporaryReadFailure() : mode === "empty" ? decodeSubs([], null)
      : mode === "replace" ? decodeSubs([sub2Summary], null) : cursor === "sub-p2" ? decodeSubs([rawSubs.data.rows[1]], null) : decodeSubs([rawSubs.data.rows[0]], "sub-p2")),
    submissionDetails: id => (id === "sub-2" ? (sub2Fail ? new TemporaryReadFailure() : sub2Detail) : sub1Detail),
  });
  await pane.show({kind: "ticket", project: "proj-demo", id: "task-1", title: "CL-101"}, "ticket:1");
  const body = globalThis.document.getElementById("detail-body");
  assert.ok(pane.paths().some(p => p.includes("/submissions?")) && pane.paths().some(p => p.includes("/submissions/sub-1")));
  assert.match(body.textContent, /chromium-320px-layout/);
  await pane.loadWork(true);
  assert.equal(pane.extras.submissions.rows.length, 2);

  mode = "replace";
  await assert.rejects(() => pane.load("passive"), TemporaryReadFailure);
  assert.equal(pane.extras.selectedSubmissionId, "sub-2");
  assert.equal(pane.extras.submission, null, "mismatched sub-1 cleared before sub-2 fetch");
  assert.ok(pane.paths().some(p => p.includes("/submissions/sub-2")) && !pane.paths().some(p => p.includes("/submissions/sub-1")));
  assert.doesNotMatch(body.textContent, /chromium-320px-layout|No submission results recorded yet\./);
  assert.ok(byKey(body, "work:retry"));
  sub2Fail = false;
  await pane.loadWork(false);
  assert.match(body.textContent, /webkit-27-replacement/);
  assert.doesNotMatch(body.textContent, /chromium-320px-layout/);

  mode = "empty";
  await pane.load("passive");
  assert.equal(pane.extras.submission, null);
  assert.match(body.textContent, /No submission results recorded yet\./);
  mode = "error";
  await pane.load("enter");
  assert.ok(failed.some(e => e instanceof TemporaryReadFailure));
});

test("production Notes opens Wasm NoteDetail with rich Source and page-2 MediaInspector; enforces parent scope & Desktop Copy (F11, F12)", {skip}, async () => {
  const page2Sha = "d".repeat(64);
  const contentJson = JSON.stringify({schema_version: 1, blocks: [{block_id: "m1", type: "media", fallback: "See page-2 screenshot",
    attachment_ref: {attachment_id: "att-p2-img", sha256: page2Sha, representation: "original"}}]});
  const rawNote = JSON.parse(readRaw("note-detail.json"));
  rawNote.data.item = {...rawNote.data.item, text: "See page-2 screenshot", content_json: contentJson, content_verified: true};
  const decodedNote = JSON.parse(core.decodeNoteDetail(JSON.stringify(rawNote), JSON.stringify({project_id: "proj-demo", parent_id: "msg-1"})));
  const decodedHistory = JSON.parse(core.decodeTicketHistory(readRaw("ticket-history.json"), JSON.stringify({project_id: "proj-demo", parent_id: "task-1"})));
  const wrongParent = JSON.parse(core.decodeNoteDetail(JSON.stringify({data: {...rawNote.data, item: {...rawNote.data.item, id: "msg-other", parent_id: "task-999"}}}),
    JSON.stringify({project_id: "proj-demo", parent_id: "msg-other"})));
  const {pane, openedMedia, reads} = createPanelRig({
    historyPage: decodedHistory,
    noteDetails: {"msg-1": decodedNote, "msg-other": wrongParent},
    attachmentsPages: cursor => (cursor === "att-p2"
      ? {rows: [
        {id: "att-p2-img", project_id: "proj-demo", task_id: "task-1", version: "1", sha256: page2Sha, media_type: "image/png", display_name: "page2.png", preview_available: false, availability: "available", size: "512"},
        {id: "att-p2-miss", project_id: "proj-demo", task_id: "task-1", version: "1", sha256: "e".repeat(64), media_type: "image/png", display_name: "gone.png", preview_available: false, availability: "missing", size: "512"},
      ], has_more: false, next_cursor: null}
      : {rows: readReply("ticket-attachments-more.json").rows, has_more: true, next_cursor: "att-p2"}),
  });
  await pane.show({kind: "ticket", project: "proj-demo", id: "task-1", title: "CL-101"}, "ticket:1");
  const body = globalThis.document.getElementById("detail-body");
  const tabs = body.querySelectorAll("BUTTON").filter(b => b.getAttribute("role") === "tab");
  const panels = body.querySelectorAll("DIV").filter(d => d.getAttribute("role") === "tabpanel");
  assert.equal(tabs.length, 4);
  for (const tab of tabs) assert.ok(panels.find(p => p.getAttribute("id") === tab.getAttribute("aria-controls")));

  pane.selectSegment("notes");
  await flush();
  const fullBtn = byKey(body, "note-full:msg-1");
  assert.ok(fullBtn, "production Notes renders Show full note for rich msg-1");
  fullBtn.listeners.get("click")[0]();
  await flush();
  assert.ok(reads.some(r => r.decoder === "decodeNoteDetail" && r.path.includes("/messages/msg-1")));
  byKey(body, "source:note:msg-1").listeners.get("click")[0]();
  assert.match(body.textContent, /Stored rich JSON/);
  assert.ok(body.textContent.includes(contentJson));
  const mediaBtn = byKey(body, "rich-media:att-p2-img");
  assert.ok(mediaBtn, "production NoteCard exposes Inspect attachment button");
  mediaBtn.listeners.get("click")[0]({currentTarget: mediaBtn});
  await flush();
  assert.equal(openedMedia[0].items[0].sha256, page2Sha);
  await assert.rejects(() => pane.notesState.loadNoteDetail({reader: pane.app.reader, project: "proj-demo", messageId: "msg-other", parentKind: "ticket", parentId: "task-1"}));
  assert.equal(await pane.openEmbeddedMedia({attachmentId: "att-p2-img", sha256: "f".repeat(64)}, mediaBtn), false);
  assert.equal(await pane.openEmbeddedMedia({attachmentId: "att-p2-miss", sha256: "e".repeat(64)}, mediaBtn), false);
  const {renderNoteCard} = await import("./note-card.js");
  const unverified = renderNoteCard(decodedHistory.rows[1], {detail: {...decodedNote.item, content_verified: false}, onOpenMedia: () => {}});
  assert.match(unverified.textContent, /Rich view unavailable/);
  assert.equal(byKey(unverified, "rich-media:att-p2-img"), null, "unverified rich JSON must not expose Inspect");
  await pane.notesState.reconcileHistory([], {});
  assert.equal(pane.notesState.details.size, 0, "removed History row evicts cached detail");
});

test("a note offers Reload only when History is ahead or the detail read failed", async () => {
  const {renderNoteCard} = await import("./note-card.js");
  const row = readReply("ticket-history.json").rows[1], item = readReply("note-detail.json").item;
  const host = {can: action => action === "note_correct"};
  for (const [history, detail, label, reload] of [
    [null, "corrected", "Corrected", false], ["corrected", null, "Corrected", true],
    ["corrected", "retracted", "Retracted", false], ["retracted", "corrected", "Retracted", true],
    ["retracted", "retracted", "Retracted", false],
  ]) {
    const card = renderNoteCard({...row, revision_state: history}, {
      detail: {...item, revision_state: detail, is_own: true}, host, onCorrect: () => {}, onLoadDetail: () => {},
    });
    assert.equal(byKey(card, "note-rev:msg-1")?.textContent, label + " · original retained");
    assert.equal(byKey(card, "note-full:msg-1")?.textContent, reload ? "Reload note" : undefined);
    assert.equal(Boolean(byKey(card, "note-correct:msg-1")), label !== "Retracted");
  }
});

test("a late corrected detail cannot replace a confirmed retraction on the open note", async () => {
  const {NotesPanelState} = await import("./detail-notes.js");
  const notes = new NotesPanelState(), item = readReply("note-detail.json").item;
  const withdrawn = {...item, revision_state: "retracted", revisions: [...item.revisions, {kind: "retraction", text: "Withdrawn"}]};
  const {app} = createPanelRig({noteDetails: () => ({item})});
  const opts = {reader: app.reader, project: "proj-demo", messageId: item.id, parentKind: "ticket", parentId: item.parent_id};
  notes.details.set(item.id, withdrawn);
  assert.deepEqual(await notes.loadNoteDetail(opts), withdrawn);
  assert.deepEqual(notes.details.get(item.id), withdrawn);
  notes.reset();
  assert.deepEqual(await notes.loadNoteDetail(opts), item);
});

test("Desktop Acceptance Copy omits Brief intent", () => {
  const copied = [], bWrap = globalThis.document.createElement("div"), dWrap = globalThis.document.createElement("div");
  bWrap.append(...renderTicketDetail(readReply("ticket-detail.json").item, {openSources: new Set(["source:acceptance:acc-1"]), onCopySource: raw => copied.push(raw)}));
  byKey(bWrap, "source:acceptance:acc-1:copy").listeners.get("click")[0]();
  assert.match(copied[0], /Measured heights preserve scroll anchor/);
  dWrap.append(...renderTicketDetail(readReply("ticket-detail.json").item, {host: {available: true, can: k => k === "copy_text"}, openSources: new Set(["source:brief:task-1", "source:acceptance:acc-1"]), onCopySource: () => {}}));
  assert.ok(byKey(dWrap, "source:brief:task-1:copy"));
  assert.equal(byKey(dWrap, "source:acceptance:acc-1:copy"), null);
});

test("Work folds verification info and Request buttons carry project, status and request ID to Needs You (F05, F06)", async () => {
  const reqs = readReply("ticket-requests.json").rows;
  const {pane, navCalls} = createPanelRig({requests: {rows: reqs}});
  await pane.show({kind: "ticket", project: "proj-demo", id: "task-1", title: "CL-101"}, "ticket:1");
  const reviewNodes = reviewRows(readReply("ticket-review.json").rows);
  const detailsEls = reviewNodes.flatMap(n => n.querySelectorAll("DETAILS"));
  assert.ok(detailsEls.length >= 2);
  for (const d of detailsEls) assert.equal(Boolean(d.getAttribute("open")), false);
  const outside = n => (n.tagName === "DETAILS" ? "" : n.childNodes?.length ? n.childNodes.map(outside).join(" ") : (n.textContent ?? ""));
  const visible = reviewNodes.map(outside).join("\n");
  assert.doesNotMatch(visible, /\bsub-1\b|aaaaaaaaaaaa|Revision/i);
  assert.match(visible, /Auditor/);
  openRequestInInbox(pane, reqs[0]);
  assert.deepEqual([navCalls.at(-1).inbox.status, pane.view.kind, pane.view.id], ["open", "request", "req-1"]);
  openRequestInInbox(pane, reqs[1]);
  assert.deepEqual([navCalls.at(-1).inbox.status, pane.view.kind, pane.view.id], ["answered", "request", "req-0"]);
});
