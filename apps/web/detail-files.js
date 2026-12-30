/* CL-864 T4: Files panel, still thumbnails, Earlier files with restore-link flow, native hand-out & ID lookups.
 * Registers with `detailSegments` for Ticket Files tab. Covers Rows 61 (Quick Look), 97, 98, 100, 156. */
import {detailSegments} from "./detail-segments.js";
import {button, disclosure, el, note} from "./dom.js";
import {attachmentItem, downloadLink, mediaCards} from "./media-view.js";
import {formatStamp, plainText} from "./note-delivery.js";

const textExtensions = /\.(md|markdown|txt|log|json|xml|trx|xcresult|csv|tsv|yaml|yml|toml)$/i;

function collectHandleMap(list, keyField) {
  const out = new Map();
  for (const item of list ?? []) if (item?.[keyField] && item?.handle) out.set(item[keyField], item.handle);
  return out;
}

/** Parse a `handles` host reply into Maps of attachment ID -> opaque handle and URL -> opaque handle. */
export function indexFileHandles(reply) {
  let parsed = reply;
  if (typeof reply?.handles === "string") {
    try { parsed = JSON.parse(reply.handles); } catch { parsed = null; }
  }
  return {
    files: collectHandleMap(parsed?.files, "id"),
    earlier: collectHandleMap(parsed?.earlier_files, "id"),
    links: collectHandleMap(parsed?.links, "url"),
  };
}

const sizeUnits = ["B", "KB", "MB", "GB"];

/** Human-readable byte size, or null when missing/invalid. */
export function humanFileSize(bytes) {
  if (bytes === null || bytes === undefined || bytes === "") return null;
  let size = Number(bytes), unit = 0;
  if (!Number.isFinite(size) || size < 0) return null;
  while (size >= 1024 && unit < sizeUnits.length - 1) { size /= 1024; unit += 1; }
  return `${unit === 0 ? size : size.toFixed(1)} ${sizeUnits[unit]}`;
}

/** Honest in-place reason for cleaned, missing, or source-machine files (Row 98); null when available. */
export function fileAvailabilityNote(row) {
  if (row.cleaned_at) return `Original cleaned on ${formatStamp(row.cleaned_at)}.`;
  if (row.is_reference) return "Stored on another computer.";
  const avail = row.availability;
  if (!avail || avail === "available") return null;
  if (avail === "cleaned") return "Original removed during retention cleanup.";
  if (avail === "missing") return "File bytes are missing.";
  if (avail === "remote" || avail === "source_machine") return "Stored on another computer.";
  return `File unavailable (${plainText(avail)}).`;
}

/** Desktop-only "Find a source run by ID…" button (Row 156); returns null in a browser. */
export function sourceLookupButton(ctx) {
  if (!ctx?.host?.can("source_lookup") || !ctx.projectId || !ctx.taskId) return null;
  return button("Find a source run by ID…", () => void ctx.host.ask("source_lookup",
    {project_id: ctx.projectId, task_id: ctx.taskId}).catch(() => {}),
  {className: "files-tool-btn", data: {key: "work:source-lookup"}});
}

function filesToolbar(ctx) {
  if (!ctx.host?.available) return null;
  const project = ctx.projectId, task = ctx.taskId, revision = ctx.detail?.summary?.revision;
  if (!project || !task) return null;
  const buttons = [
    revision && ctx.host.can("files_add")
      ? button("Add…", () => void ctx.host.ask("files_add", {project_id: project, task_id: task, revision: String(revision)}).catch(() => ctx.onError?.()),
        {className: "files-tool-btn primary", data: {key: "files:add"}}) : null,
    ctx.host.can("file_lookup")
      ? button("Find a file by ID…", () => void ctx.host.ask("file_lookup", {project_id: project, task_id: task}).catch(() => {}),
        {className: "files-tool-btn", data: {key: "files:lookup"}}) : null,
  ].filter(Boolean);
  return buttons.length ? el("div", {className: "files-toolbar"}, ...buttons) : null;
}

function desktopFileActions({row, available, handle, ctx}) {
  const actions = [];
  if (ctx.host.owner?.active) handle = row.id;
  if (!handle) return actions;
  if (available && ctx.host.can("hand_out")) {
    const open = () => (ctx.onHandOut
      ? ctx.onHandOut(handle)
      : void ctx.host.ask("hand_out", {project_id: ctx.projectId, handle}).catch(() => {}));
    actions.push(button("Quick Look / Open…", open, {className: "files-action-btn", data: {key: `file-handout:${row.id}`}}));
  }
  if (ctx.host.can("file_manage")) {
    const manage = () => (ctx.onManageFile
      ? ctx.onManageFile(handle, row)
      : void ctx.host.ask("file_manage", {project_id: ctx.projectId, task_id: ctx.taskId, handle}).catch(() => {}));
    actions.push(button("Manage…", manage, {className: "files-action-btn", data: {key: `file-manage:${row.id}`}}));
  }
  return actions;
}

const canDownload = (host, item) => (!host?.available || host.owner?.active) && !item?.kind && item?.download;

function fileRowActions({row, item, card, handle, ctx}) {
  const actions = [];
  const available = !fileAvailabilityNote(row);
  if (available && ctx.onInspectText && textExtensions.test(row.display_name ?? "") && item?.path) {
    actions.push(button("Inspect text", event => ctx.onInspectText(item, event.currentTarget),
      {className: "link small", data: {key: `text:${row.id}`}}));
  }
  if (ctx.host?.available) actions.push(...desktopFileActions({row, available, handle, ctx}));
  if (canDownload(ctx.host, item) && available && !card) actions.push(downloadLink(item));
  return actions.length ? el("div", {className: "file-row-actions"}, ...actions) : null;
}

function renderLinkedFileRow({row, item, card, handle, ctx}) {
  const issue = fileAvailabilityNote(row);
  const metaParts = [
    humanFileSize(row.size),
    row.added_at ? `Added ${formatStamp(row.added_at)}` : null,
    row.kept === false ? "Original removed" : null,
  ].filter(Boolean);
  const onKeydown = event => {
    if (event.key !== " " || event.target !== event.currentTarget) return;
    event.preventDefault();
    if (ctx.host?.can("hand_out") && handle && !issue) {
      void (ctx.onHandOut ? ctx.onHandOut(handle) : ctx.host.ask("hand_out", {project_id: ctx.projectId, handle}).catch(() => {}));
    } else if (item?.kind && ctx.media?.open) {
      ctx.media.open([item], 0, event.currentTarget, "single");
    }
  };
  return el("li", {className: "file-card", attrs: {tabindex: "0"}, data: {key: `file:${row.id}`}, on: {keydown: onKeydown}},
    el("div", {className: "file-card-head"},
      el("span", {className: "file-name", text: plainText(row.display_name)}),
      metaParts.length ? el("span", {className: "micro quiet", text: metaParts.join(" · ")}) : null),
    row.description ? el("p", {className: "file-desc small quiet", text: plainText(row.description)}) : null,
    issue ? note(issue, "file-issue small") : (card ?? null),
    fileRowActions({row, item, card, handle, ctx}));
}

function renderEarlierFileRow(row, handle, ctx) {
  const metaParts = [
    humanFileSize(row.size),
    row.unlinked_at ? `Unlinked ${formatStamp(row.unlinked_at)}` : null,
  ].filter(Boolean);
  // Earlier files have no bytes, version, digest, preview, Download or hand_out — only Restore link via file_manage handle.
  if (ctx.host?.owner?.active) handle = row.id;
  const canRestore = Boolean(row.can_restore && ctx.host?.can("file_manage") && handle);
  return el("li", {className: "earlier-file-row", data: {key: `earlier-file:${row.id}`}},
    el("div", {className: "file-card-head"},
      el("span", {className: "file-name", text: plainText(row.name)}),
      metaParts.length ? el("span", {className: "micro quiet", text: metaParts.join(" · ")}) : null),
    row.description ? el("p", {className: "file-desc small quiet", text: plainText(row.description)}) : null,
    row.reason ? el("p", {className: "micro quiet", text: plainText(row.reason)}) : null,
    canRestore ? el("div", {className: "file-row-actions"},
      button("Restore link…", () => (ctx.onRestoreFile
        ? ctx.onRestoreFile(handle, row)
        : void ctx.host.ask("file_manage", {project_id: ctx.projectId, task_id: ctx.taskId, handle}).catch(() => {})),
      {className: "files-action-btn", data: {key: `earlier-restore:${row.id}`}})) : null);
}

function renderEarlierSection(ctx) {
  const earlier = ctx.earlierFiles;
  const rows = earlier?.rows ?? [];
  if (!rows.length && !earlier?.error) return null;
  const handles = ctx.earlierHandles ?? null;
  const content = () => {
    const nodes = [];
    if (earlier?.error) nodes.push(note(plainText(earlier.error), "warning small"));
    if (rows.length) {
      nodes.push(el("ul", {className: "earlier-files-list", attrs: {"aria-label": "Earlier files"}},
        ...rows.map(row => renderEarlierFileRow(row, handles?.get?.(row.id) ?? null, ctx))));
    }
    if (earlier?.has_more && earlier?.next_cursor && ctx.onMoreEarlierFiles) {
      nodes.push(button("Load more earlier files", () => ctx.onMoreEarlierFiles(),
        {className: "link micro", data: {key: "more:earlier-files"}}));
    }
    return nodes;
  };
  return disclosure({
    label: `Earlier files (${rows.length})`, key: "files:earlier", expanded: Boolean(ctx.earlierOpen),
    onToggle: (_, next) => ctx.onToggleEarlier?.(next), content,
  });
}

function linkedFilesList(attState, ctx) {
  const rows = attState.rows ?? [];
  if (!rows.length && attState.error) return null;
  if (!rows.length) return note(attState.status === "loading" ? "Loading files…" : "No files linked.", "hint");
  const items = rows.map(row => (ctx.media?.selector ? attachmentItem(row, ctx.media.selector) : null));
  const cards = ctx.media ? mediaCards(items.filter(Boolean), ctx.media) : [];
  let cardIdx = 0;
  return el("ul", {className: "files-list", attrs: {"aria-label": "Linked files"}},
    ...rows.map((row, idx) => {
      const item = items[idx];
      const card = item && cards.length ? cards[cardIdx++] : null;
      return renderLinkedFileRow({row, item, card, handle: ctx.fileHandles?.get?.(row.id) ?? null, ctx});
    }));
}

function filesMoreButton(attState, ctx) {
  if (!attState.next || !(ctx.onMoreFiles || ctx.onMore)) return null;
  const load = () => (ctx.onMoreFiles ? ctx.onMoreFiles() : ctx.onMore("attachments"));
  return button(attState.status === "loading" ? "Loading…" : "Load more files", load,
    {className: "link", data: {key: "more:attachments"}, attrs: {disabled: attState.status === "loading"}});
}

/** Render the shared Ticket Files panel: toolbar, thumbnails/inspector, in-place reasons and folded Earlier files. */
export function renderFilesPanel(ctx = {}) {
  const attState = ctx.attachments ?? ctx.state?.get?.("attachments") ?? {rows: [], next: null, status: "ready", error: null};
  return el("section", {className: "detail-section detail-files-panel", attrs: {"aria-label": "Files"}},
    filesToolbar(ctx),
    attState.error ? note(plainText(attState.error), "warning small") : null,
    linkedFilesList(attState, ctx),
    filesMoreButton(attState, ctx),
    renderEarlierSection(ctx));
}

detailSegments.register("ticket", "files", renderFilesPanel);
