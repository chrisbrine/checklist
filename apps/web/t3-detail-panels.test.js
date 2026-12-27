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
const {renderRichText} = await import("./rich-draw.js");
const {projectSelector} = await import("./routes.js");
const {writeTicketsPlace} = await import("./ticket-intents.js");

const {core, skip} = await loadWebCore();
const repliesDir = fileURLToPath(new URL("../../server/crates/checklist-web-core/tests/ticket-replies/", import.meta.url));
const readRaw = name => readFileSync(`${repliesDir}${name}`, "utf8");
const readReply = name => JSON.parse(readRaw(name)).data;
const selector = projectSelector("proj-demo");
const byKey = (root, key) => root.querySelectorAll("BUTTON").find(b => b.dataset?.key === key) ?? null;

function makePanelReader({attachmentsPages, submissionsPages, submissionDetails = {}, requests, earlier}, reads) {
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

test("Work tracks paths, clears stale checks on Wasm-decoded empty refresh, shows error+Retry and pages Load more", {skip}, async () => {
  const scope = JSON.stringify({project_id: "proj-demo", parent_id: "task-1"});
  const subDetailScope = JSON.stringify({project_id: "proj-demo", parent_id: "task-1", object_id: "sub-1"});
  const rawSubs = JSON.parse(readRaw("submissions.json"));
  const page1Decoded = JSON.parse(core.decodeSubmissions(JSON.stringify({data: {...rawSubs.data, rows: [rawSubs.data.rows[0]], has_more: true, next_cursor: "sub-p2"}}), scope));
  const page2Decoded = JSON.parse(core.decodeSubmissions(JSON.stringify({data: {...rawSubs.data, rows: [rawSubs.data.rows[1]], has_more: false, next_cursor: null}}), scope));
  const emptyDecoded = JSON.parse(core.decodeSubmissions(JSON.stringify({data: {...rawSubs.data, rows: [], has_more: false, next_cursor: null}}), scope));
  const detailDecoded = JSON.parse(core.decodeSubmissionDetail(readRaw("submission-detail.json"), subDetailScope));

  let mode = "paged";
  const {pane, failed} = createPanelRig({
    place: writeTicketsPlace({project: "proj-demo", segment: "work"}),
    submissionsPages: cursor => {
      if (mode === "error") return new TemporaryReadFailure();
      if (mode === "empty") return emptyDecoded;
      return cursor === "sub-p2" ? page2Decoded : page1Decoded;
    },
    submissionDetails: {"sub-1": detailDecoded},
  });
  await pane.show({kind: "ticket", project: "proj-demo", id: "task-1", title: "CL-101"}, "ticket:1");
  const body = globalThis.document.getElementById("detail-body");
  assert.ok(pane.paths().some(p => p.includes("/submissions?")), "paths() includes submissions list");
  assert.ok(pane.paths().some(p => p.includes("/submissions/sub-1")), "paths() includes active submission detail");
  assert.match(body.textContent, /chromium-320px-layout/);
  assert.ok(byKey(body, "more:submissions"), "Load more button renders when next cursor exists");

  await pane.loadWork(true);
  assert.equal(pane.extras.submissions.rows.length, 2, "Load more appends page 2");
  assert.equal(byKey(body, "more:submissions"), null);

  mode = "empty";
  await pane.load("passive");
  assert.equal(pane.extras.submission, null, "empty refresh clears stale submission");
  assert.doesNotMatch(body.textContent, /chromium-320px-layout/, "stale check disappears immediately");
  assert.match(body.textContent, /No submission results recorded yet\./);

  mode = "error";
  await assert.rejects(() => pane.load("passive"), TemporaryReadFailure);
  assert.doesNotMatch(body.textContent, /No submission results recorded yet\./, "error hides false empty message");
  assert.ok(byKey(body, "work:retry"), "error exposes Retry button");
  await pane.load("enter");
  assert.ok(failed.some(e => e instanceof TemporaryReadFailure));
  mode = "paged";
  await pane.loadWork(false);
  assert.match(body.textContent, /chromium-320px-layout/, "Retry recovers submission checks");
});

test("real Wasm decodeNoteDetail opens page-2 attachment in MediaInspector and Desktop Acceptance Copy omits Brief intent (F11, F12)", {skip}, async () => {
  const page2Sha = "d".repeat(64);
  const {pane, openedMedia} = createPanelRig({
    attachmentsPages: cursor => (cursor === "att-p2"
      ? {rows: [
        {id: "att-p2-img", project_id: "proj-demo", task_id: "task-1", version: "1", sha256: page2Sha,
          media_type: "image/png", display_name: "page2.png", preview_available: false, availability: "available", size: "512"},
        {id: "att-p2-miss", project_id: "proj-demo", task_id: "task-1", version: "1", sha256: "e".repeat(64),
          media_type: "image/png", display_name: "gone.png", preview_available: false, availability: "missing", size: "512"},
      ], has_more: false, next_cursor: null}
      : {rows: readReply("ticket-attachments-more.json").rows, has_more: true, next_cursor: "att-p2"}),
  });
  await pane.show({kind: "ticket", project: "proj-demo", id: "task-1", title: "CL-101"}, "ticket:1");
  const body = globalThis.document.getElementById("detail-body");
  const tabs = body.querySelectorAll("BUTTON").filter(b => b.getAttribute("role") === "tab");
  const panels = body.querySelectorAll("DIV").filter(d => d.getAttribute("role") === "tabpanel");
  assert.equal(tabs.length, 4);
  for (const tab of tabs) assert.ok(panels.find(p => p.getAttribute("id") === tab.getAttribute("aria-controls")));

  const rawNote = JSON.parse(readRaw("note-detail.json"));
  rawNote.data.item.text = "See page-2 screenshot";
  rawNote.data.item.content_json = JSON.stringify({
    schema_version: 1,
    blocks: [{block_id: "m1", type: "media", fallback: "See page-2 screenshot", attachment_ref: {attachment_id: "att-p2-img", sha256: page2Sha, representation: "original"}}],
  });
  const decodedNote = JSON.parse(core.decodeNoteDetail(JSON.stringify(rawNote), JSON.stringify({project_id: "proj-demo", parent_id: "msg-1"}))).item;
  const noteNode = renderRichText(decodedNote.text, {contentJson: decodedNote.content_json, showSource: true, sourceOpen: true, onOpenMedia: (r, t) => pane.openEmbeddedMedia(r, t)});
  assert.match(noteNode.textContent, /Stored rich JSON/);
  const mediaBtn = byKey(noteNode, "rich-media:att-p2-img");
  assert.ok(mediaBtn);
  assert.equal(await pane.openEmbeddedMedia({attachmentId: "att-p2-img", sha256: page2Sha}, mediaBtn), true, "resolves authorized page-2 attachment");
  assert.equal(openedMedia[0].items[0].sha256, page2Sha);
  assert.equal(await pane.openEmbeddedMedia({attachmentId: "att-p2-img", sha256: "f".repeat(64)}, mediaBtn), false, "wrong digest refused");
  assert.equal(await pane.openEmbeddedMedia({attachmentId: "att-p2-miss", sha256: "e".repeat(64)}, mediaBtn), false, "missing page-2 row refused");

  const copied = [];
  const browserNodes = renderTicketDetail(readReply("ticket-detail.json").item, {
    openSources: new Set(["source:acceptance:acc-1"]), onCopySource: raw => copied.push(raw),
  });
  const browserWrap = globalThis.document.createElement("div");
  browserWrap.append(...browserNodes);
  byKey(browserWrap, "source:acceptance:acc-1:copy").listeners.get("click")[0]();
  assert.match(copied[0], /Measured heights preserve scroll anchor/);

  const sent = [];
  const desktopNodes = renderTicketDetail(readReply("ticket-detail.json").item, {
    host: {available: true, can: k => k === "copy_text"},
    openSources: new Set(["source:brief:task-1", "source:acceptance:acc-1"]),
    onCopySource: raw => sent.push(raw),
  });
  const desktopWrap = globalThis.document.createElement("div");
  desktopWrap.append(...desktopNodes);
  assert.ok(byKey(desktopWrap, "source:brief:task-1:copy"), "Desktop Brief keeps Copy");
  assert.equal(byKey(desktopWrap, "source:acceptance:acc-1:copy"), null, "Desktop Acceptance omits misdirected Brief copy_text button");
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
