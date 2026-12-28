/* CL-864 T4 unit & contract tests: Files panel, thumbnails, in-place reasons, Earlier files, opaque handles & ID lookups. */
import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";

installDom();
const {detailSegments} = await import("./detail-segments.js");
const {
  fileAvailabilityNote, humanFileSize, indexFileHandles, renderFilesPanel, sourceLookupButton,
} = await import("./detail-files.js");
const {TicketHost} = await import("./ticket-intents.js");
const {projectSelector} = await import("./routes.js");

const sha = "b".repeat(64);
const now = "2026-12-26T17:10:00Z";
const fileHandle = "0123456789abcdef0123456789abcdef";
const earlierHandle = "fedcba9876543210fedcba9876543210";

const trigger = (node, kind, extra = {}) => {
  (node.listeners.get(kind) ?? []).forEach(h => h({currentTarget: node, target: node, preventDefault() {}, ...extra}));
};

function filesHostStub() {
  const intents = [];
  const capabilities = ["files_add", "file_manage", "file_lookup", "source_lookup", "hand_out"];
  const host = new TicketHost({__checklistHost: {version: 1, capabilities, request: (kind, payload) => intents.push({kind, payload})}});
  return {host, intents};
}

function fakeMedia() {
  const opened = [];
  return {
    opened,
    selector: projectSelector("proj-demo"),
    shelf: {image: (key, src, attrs) => Object.assign(document.createElement("img"), {src, alt: attrs.alt})},
    open: (items, index, trigger, mode) => opened.push({items, index, mode}),
  };
}

const sampleAttachments = [
  {
    id: "att-img", project_id: "proj-demo", task_id: "task-1", version: "1", sha256: sha,
    media_type: "image/png", display_name: "capture.png", preview_available: true,
    preview: {version: "1", sha256: "c".repeat(64)}, availability: "available",
    revision: "2", size: "24576", description: "Main screen capture", kept: true, is_reference: false, added_at: now,
  },
  {
    id: "att-cleaned", project_id: "proj-demo", task_id: "task-1", version: "1", sha256: sha,
    media_type: "image/png", display_name: "old-render.png", preview_available: false, availability: "cleaned",
    revision: "3", size: "102400", description: "Cleaned build capture", kept: false, cleaned_at: now, is_reference: false, added_at: now,
  },
  {
    id: "att-remote", project_id: "proj-demo", task_id: "task-1", version: "1", sha256: sha,
    media_type: "application/octet-stream", display_name: "build.zip", preview_available: false, availability: "available",
    revision: "1", size: "5242880", description: null, kept: true, is_reference: true, added_at: now,
  },
];

const sampleEarlier = {
  rows: [
    {
      id: "att-old-1", project_id: "proj-demo", task_id: "task-1", revision: "4",
      name: "draft-layout.png", size: "48120", description: "Unlinked draft",
      added_at: now, unlinked_at: now, can_restore: true, reason: null,
    },
    {
      id: "att-old-2", project_id: "proj-demo", task_id: "task-1", revision: "2",
      name: "purged-trace.log", size: "12040", description: null,
      added_at: now, unlinked_at: now, can_restore: false, reason: "Removed during retention cleanup",
    },
  ],
  has_more: false,
  next_cursor: null,
};

test("detailSegments registers T4 Files renderer and parses host handles JSON", () => {
  assert.equal(detailSegments.has("ticket", "files"), true);
  const indexed = indexFileHandles({
    handles: JSON.stringify({
      files: [{id: "att-img", handle: fileHandle}],
      earlier_files: [{id: "att-old-1", handle: earlierHandle}],
      links: [{url: "https://example.com", handle: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}],
    }),
  });
  assert.equal(indexed.files.get("att-img"), fileHandle);
  assert.equal(indexed.earlier.get("att-old-1"), earlierHandle);
  assert.equal(indexed.links.get("https://example.com"), "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
  assert.equal(humanFileSize("2048"), "2.0 KB");
  assert.equal(humanFileSize(null), null);
});

test("in-place reasons cover cleaned, missing and remote reference files", () => {
  assert.match(fileAvailabilityNote({cleaned_at: now}), /Original cleaned on/);
  assert.match(fileAvailabilityNote({is_reference: true, availability: "available"}), /another computer/);
  assert.match(fileAvailabilityNote({availability: "missing"}), /missing/i);
  assert.equal(fileAvailabilityNote({availability: "available"}), null);
});

test("browser Files panel hides desktop-only buttons, shows thumbnails/reasons/Earlier files, and hides raw SHA-256", () => {
  const media = fakeMedia();
  const panel = renderFilesPanel({
    projectId: "proj-demo", taskId: "task-1", media, earlierOpen: true,
    attachments: {rows: sampleAttachments, next: null, status: "ready", error: null},
    earlierFiles: sampleEarlier,
  });
  assert.equal(panel.querySelector('[data-key="files:add"]'), null, "no dead Add button in browser");
  assert.equal(panel.querySelector('[data-key="files:lookup"]'), null, "no dead Find file button in browser");
  assert.equal(panel.querySelector('[data-key="file-handout:att-img"]'), null, "no Quick Look hand-out in browser");
  assert.equal(panel.querySelector('[data-key="earlier-restore:att-old-1"]'), null, "no Restore link in browser");
  assert.equal(sourceLookupButton({projectId: "proj-demo", taskId: "task-1"}), null, "no source lookup in browser");

  const text = panel.textContent;
  assert.match(text, /capture\.png/);
  assert.match(text, /old-render\.png/);
  assert.match(text, /Original cleaned on/);
  assert.match(text, /Original removed/);
  assert.match(text, /Stored on another computer/);
  assert.match(text, /Earlier files \(2\)/);
  assert.match(text, /draft-layout\.png/);
  assert.match(text, /Removed during retention cleanup/);
  assert.doesNotMatch(text, new RegExp(sha), "no SHA-256 visible in Files list");
  assert.doesNotMatch(text, /att-img|att-old-1/, "no raw attachment IDs in Files list");

  // Earlier files NEVER render Download or preview images.
  const earlierList = panel.querySelectorAll("UL").find(node => node.classes.has("earlier-files-list"));
  assert.ok(earlierList);
  assert.equal(earlierList.querySelectorAll("A").length, 0);
  assert.equal(earlierList.querySelectorAll("IMG").length, 0);

  // Advice a-2: available non-media file with ctx.media renders strictly ONE Download link (no duplicate).
  const pdfPanel = renderFilesPanel({
    projectId: "proj-demo", taskId: "task-1", media,
    attachments: {
      rows: [{
        id: "att-bin", project_id: "proj-demo", task_id: "task-1", version: "1", sha256: sha,
        media_type: "application/zip", display_name: "archive.zip", preview_available: false,
        availability: "available", revision: "1", size: "4096", description: null, kept: true, is_reference: false, added_at: now,
      }],
      next: null, status: "ready", error: null,
    },
  });
  assert.equal(pdfPanel.querySelectorAll("A").length, 1, "available non-media file renders exactly one Download link");
});

test("desktop Files panel emits only opaque-handle hand_out / file_manage intents and both ID lookups", () => {
  const {host, intents} = filesHostStub();
  const media = fakeMedia();
  const detail = {summary: {revision: "5"}};
  const panel = renderFilesPanel({
    projectId: "proj-demo", taskId: "task-1", host, media, earlierOpen: true, detail,
    attachments: {rows: sampleAttachments, next: null, status: "ready", error: null},
    earlierFiles: sampleEarlier,
    fileHandles: new Map([["att-img", fileHandle], ["att-cleaned", "11111111111111111111111111111111"]]),
    earlierHandles: new Map([["att-old-1", earlierHandle], ["att-old-2", "22222222222222222222222222222222"]]),
  });

  detail.summary.revision = "6";
  trigger(panel.querySelector('[data-key="files:add"]'), "click");
  assert.deepEqual(intents.at(-1), {kind: "files_add", payload: {project_id: "proj-demo", task_id: "task-1", revision: "5"}});
  const unbound = renderFilesPanel({projectId: "proj-demo", taskId: "task-1", host, media});
  assert.equal(unbound.querySelector('[data-key="files:add"]'), null);

  trigger(panel.querySelector('[data-key="files:lookup"]'), "click");
  assert.deepEqual(intents.at(-1), {kind: "file_lookup", payload: {project_id: "proj-demo", task_id: "task-1"}});

  const srcBtn = sourceLookupButton({projectId: "proj-demo", taskId: "task-1", host});
  trigger(srcBtn, "click");
  assert.deepEqual(intents.at(-1), {kind: "source_lookup", payload: {project_id: "proj-demo", task_id: "task-1"}});

  // Available file gets Quick Look / Open… via opaque handle only; cleaned file gets NO Quick Look / Open… button.
  trigger(panel.querySelector('[data-key="file-handout:att-img"]'), "click");
  assert.deepEqual(intents.at(-1), {kind: "hand_out", payload: {project_id: "proj-demo", handle: fileHandle}});
  assert.equal(panel.querySelector('[data-key="file-handout:att-cleaned"]'), null, "cleaned file has no hand_out button");

  // Manage link uses opaque handle.
  trigger(panel.querySelector('[data-key="file-manage:att-img"]'), "click");
  assert.deepEqual(intents.at(-1), {kind: "file_manage", payload: {project_id: "proj-demo", task_id: "task-1", handle: fileHandle}});

  // Space key on focused file row invokes hand_out on desktop.
  const imgRow = panel.querySelector('[data-key="file:att-img"]');
  trigger(imgRow, "keydown", {key: " "});
  assert.deepEqual(intents.at(-1), {kind: "hand_out", payload: {project_id: "proj-demo", handle: fileHandle}});

  // Earlier file with can_restore: true gets Restore link… via file_manage handle (NEVER hand_out); can_restore: false gets none.
  const restoreBtn = panel.querySelector('[data-key="earlier-restore:att-old-1"]');
  assert.ok(restoreBtn);
  trigger(restoreBtn, "click");
  assert.deepEqual(intents.at(-1), {kind: "file_manage", payload: {project_id: "proj-demo", task_id: "task-1", handle: earlierHandle}});
  assert.equal(panel.querySelector('[data-key="earlier-restore:att-old-2"]'), null, "unrestorable earlier file has no Restore button");
});
