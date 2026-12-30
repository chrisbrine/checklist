import {button, el, note} from "./dom.js";
import {applicationFetch, host} from "./host.js";
import {Lane} from "./loader.js";
import {ownerAllowed} from "./owner-actions.js";
import {recoveredPreview} from "./owner-admin-backup.js";
import {follow} from "./owner-admin-controls.js";
import {modal} from "./owner-dialog.js";
import {AccessRequired, readBoundedBytes, readPage} from "./read.js";

const sessions = new WeakMap();
const idPattern = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i;
const admissionPath = "/v1/owner/workspace?surface=admission";
const receiptStatuses = new Set([200, 400, 404, 409, 410, 412, 413, 428]);
const receiptBytes = 4 * 1024 * 1024;
const receiptDecoder = new TextDecoder("utf-8", {fatal: true});

function description(app, row) {
  const project = app.state.projects.find(item => item.id === row.project_id);
  if (row.project_id != null && !project) throw new Error("This project is no longer available.");
  return [row.method.replaceAll("_", " "), project?.name ?? "Installation", row.state ?? "saved",
    row.created_at ?? row.terminal_at].filter(Boolean).join(" · ");
}

function matchesScope(row, scope, operation) {
  const expected = {command_id: row.command_id, operation_id: operation, method: row.method, project_id: row.project_id};
  return Object.entries(expected).every(([key, value]) => scope[key] == null || scope[key] === value);
}

function verifiedState(row, reply) {
  const scope = reply.reconciliation ?? {};
  if (reply.command_id !== row.command_id || (row.id && reply.operation_id !== row.id) ||
      !matchesScope(row, scope, reply.operation_id)) throw new Error();
  const state = reply.command_outcome ?? scope.outcome;
  if (!state) throw new Error();
  return state;
}

async function fetchReceipt(path, signal) {
  const response = await host().fetch(path, {...applicationFetch, signal});
  signal?.throwIfAborted();
  const {status} = response;
  const type = response.headers.get("content-type")?.split(";", 1)[0].trim().toLowerCase();
  if (status === 401) { void response.body?.cancel?.().catch?.(() => {}); throw new AccessRequired(); }
  if ((!receiptStatuses.has(status) && status !== 403) || type !== "application/json") {
    void response.body?.cancel?.().catch?.(() => {});
    throw status === 403 ? new AccessRequired() : new Error("Receipt unavailable");
  }
  const reply = JSON.parse(receiptDecoder.decode(await readBoundedBytes(response, receiptBytes, signal)));
  if (status === 403 && !reply?.command_id) {
    throw reply?.error?.code === "CAPABILITY_FORBIDDEN" ? new Error("Receipt unavailable") : new AccessRequired();
  }
  return {status, reply};
}

async function receipt(view, row, target, lane) {
  const {app} = view;
  const operation = row.id != null;
  const id = operation ? row.id : row.command_id;
  const query = row.project_id == null ? "" : "?" + new URLSearchParams({project_id: row.project_id});
  const base = operation ? `/v1/operations/${encodeURIComponent(id)}` : `/v1/commands/${encodeURIComponent(id)}`;
  const path = base + query;
  target.textContent = "Checking…";
  try {
    if (!idPattern.test(id)) throw new Error();
    const {status, reply} = await app.run(lane, signal => fetchReceipt(path, signal));
    const state = verifiedState(row, reply);
    // A general receipt can include transient access material. Only show recovery coordinates.
    target.textContent = [description(app, row), "Current result · " + state, reply.error?.code,
      "Command " + row.command_id, reply.operation_id && "Operation " + reply.operation_id].filter(Boolean).join("\n");
    if (status === 200 && state === "succeeded" && row.project_id == null) {
      const preview = recoveredPreview(row.method, reply.data);
      if (preview) target.append(el("br"), follow(view, preview));
    }
  } catch (error) {
    if (error.name !== "AbortError") target.textContent = "Receipt unavailable. Check again before repeating the change.";
  }
}

function summary(data) {
  const admission = data.write_admission === "read_only" ? "Changes paused" : "Accepting changes";
  return admission + " · " + data.pending_count + " pending";
}

function details(app, session) {
  const view = modal(app, "Recent changes");
  const {body, dialog} = view;
  const lane = new Lane();
  const panel = el("div", {className: "owner-body"});
  const result = el("pre", {className: "owner-result", attrs: {role: "status"}});
  const refresh = button("Refresh queue", () => void session.load());
  body.append(refresh, panel, result);
  function draw(data) {
    lane.abort();
    result.textContent = "";
    panel.replaceChildren();
    if (!data) return panel.append(note("Queue unavailable. Try refreshing.", "warning"));
    const inspect = row => button(description(app, row), () => void receipt(view, row, result, lane), {className: "owner-option"});
    panel.append(note(summary(data), "notice"), el("h3", {text: "Last saved change"}),
      data.last_change ? inspect(data.last_change) : note("No recoverable change.", "hint"),
      el("h3", {text: "Pending changes"}), ...data.pending.map(inspect));
    if (data.pending_count > data.pending.length) panel.append(note("Showing the newest " + data.pending.length + ".", "hint"));
    panel.append(note("Check a receipt here without sending the change again. For an interrupted form, retry the exact request there.", "hint"));
  }
  session.dialog = dialog;
  session.draw = draw;
  dialog.addEventListener("close", () => {
    lane.abort();
    if (session.draw === draw) session.draw = null;
  }, {once: true});
  panel.append(note("Checking…", "hint"));
  void session.load();
}

function valid(app, data) {
  if (data?.surface !== "admission" || !["writable", "read_only"].includes(data.write_admission) ||
      !Number.isSafeInteger(data.pending_count) || !Array.isArray(data.pending) || data.pending.length > 20 ||
      data.pending.length > data.pending_count) return false;
  const visible = row => typeof row?.method === "string" && idPattern.test(row.command_id) &&
    (row.project_id == null || ownerAllowed(app, row.project_id));
  return (!data.last_change || visible(data.last_change)) &&
    data.pending.every(row => visible(row) && idPattern.test(row.id) && ["queued", "running"].includes(row.state));
}

function createSession(app) {
  const lifetime = new AbortController(), lane = new Lane();
  const banner = el("section", {className: "notice owner-strip queue-notice", attrs: {role: "status", "aria-label": "Change queue"}});
  const session = {load, close};
  const open = button("Recent changes", () => details(app, session));
  const status = note("", "small");
  banner.append(status, open);
  let timer;
  function close() {
    clearTimeout(timer);
    lifetime.abort();
    lane.abort();
    session.dialog?.close();
    banner.remove();
  }
  async function load() {
    clearTimeout(timer);
    if (lifetime.signal.aborted || !ownerAllowed(app)) return;
    let data;
    try {
      data = await app.run(lane, async signal => JSON.parse(await readPage(admissionPath, signal)).data);
      if (!valid(app, data)) data = null;
    } catch (error) {
      if (error.name === "AbortError") return;
    }
    if (lifetime.signal.aborted || !ownerAllowed(app)) return;
    paint(data);
  }
  function paint(data) {
    session.draw?.(data);
    if (!data && !banner.isConnected) return;
    if (data?.write_admission === "writable" && !data.pending_count) return banner.remove();
    status.textContent = data ? summary(data) : "Queue unavailable";
    if (!banner.isConnected) document.querySelector(".topbar").append(banner);
    if (!document.hidden) timer = setTimeout(load, 15000);
  }
  window.addEventListener("focus", load, {signal: lifetime.signal});
  document.addEventListener("visibilitychange", () => { if (!document.hidden) void load(); }, {signal: lifetime.signal});
  return session;
}

export function syncAdmission(app, active) {
  const existing = sessions.get(app);
  if (existing && active && ownerAllowed(app)) return void existing.load();
  existing?.close();
  sessions.delete(app);
  if (!active || !ownerAllowed(app)) return;
  const session = createSession(app);
  sessions.set(app, session);
  void session.load();
}

export function recentChanges(app) {
  if (!sessions.has(app)) syncAdmission(app, true);
  const session = sessions.get(app);
  if (session) details(app, session);
}
