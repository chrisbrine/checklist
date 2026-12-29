import {failureOfAll} from "./live-unread.js";
import {Unavailable} from "./loader.js";
import {AccessRequired, CapabilityRefused, CursorReset, ReadRefused, TemporaryReadFailure} from "./read.js";
import {groupPage, overviewRows, summaryPage} from "./workspace-overview-model.js";

/** Lane aborts both superseded and timed-out reads. Only the former may leave without drawing. */
export function cancelled(signal) {
  return signal.aborted && !(signal.reason instanceof TemporaryReadFailure);
}

/** Enforce the lane deadline even for a host that never settles an interrupted read. */
export async function boundedRead(signal, read) {
  signal.throwIfAborted();
  let abort;
  const stopped = new Promise((_, reject) => {
    abort = () => reject(signal.reason);
    signal.addEventListener("abort", abort, {once: true});
  });
  try {
    const value = await Promise.race([read(), stopped]);
    signal.throwIfAborted();
    return value;
  } finally {
    signal.removeEventListener("abort", abort);
  }
}

export function temporary(error) {
  return !(error instanceof AccessRequired || error instanceof CapabilityRefused || error instanceof Unavailable ||
    error instanceof ReadRefused || error instanceof CursorReset);
}

/** One delayed retry per failed read cycle. A navigation, manual retry or fresh event replaces it. */
export function retryOnce() {
  let timer;
  function cancel() { clearTimeout(timer); }
  return {cancel, schedule: retry => { cancel(); timer = setTimeout(retry, 2000); }};
}

function failed(parts, errors, name, previous, error) {
  if (error instanceof CursorReset || error instanceof AccessRequired) throw error;
  parts.failed = true;
  errors.push(error);
  if (!temporary(error)) return;
  parts.retryable = true;
  if (previous?.[name]) {
    parts[name] = previous[name];
    parts.stale = true;
  }
}

/** Take the entire selection before starting either read. The adapter owns the selector and decoding. */
export async function overviewRead(read, signal, {project, allowed, group, cursor, text, visit, previous, counts}) {
  const base = project ? {project_id: project} : {};
  const parts = {}, errors = [];
  async function part(name, query, decode) {
    let data;
    try { data = await boundedRead(signal, () => read({...base, ...query}, signal)); }
    catch (error) { return failed(parts, errors, name, previous, error); }
    // Never restore a malformed, crossed or denied reply from an earlier snapshot.
    try { parts[name] = decode(data); }
    catch (error) { parts.failed = true; errors.push(error); }
  }
  if (group) {
    const since = group === "completed_since" ? {since: visit.since} : {};
    await part("group", {surface: group, limit: 50, cursor, ...since}, data => groupPage(data, group, allowed));
  } else {
    await Promise.all([
      part("summary", {surface: "summary", text, cursor, limit: 25}, data => summaryPage(data, allowed, text ? {} : counts)),
      !text && part("overview", {surface: "overview", since: visit.since}, data => overviewRows(data, allowed)),
    ]);
  }
  if (parts.failed) parts.error = failureOfAll(errors);
  return parts;
}

export async function requestRead(read, row, signal) {
  const reply = await boundedRead(signal, () => read({surface: "request", project_id: row.project_id, id: row.id}, signal));
  const {summary, description} = reply.item;
  if (summary.id === row.id && summary.project_id === row.project_id && summary.kind === row.kind) {
    return {summary: {title: summary.title, status: summary.status}, description};
  }
  return null;
}

export async function previewRead(read, selection, signal) {
  try {
    const item = await requestRead(read, selection.row, signal);
    return {item, failed: !item};
  } catch (error) {
    if (error instanceof AccessRequired) throw error;
    return {item: temporary(error) ? selection.item : null, failed: true, retryable: temporary(error)};
  }
}

export function resultMessage(parts, searching) {
  if (parts.failed) return parts.stale ? "Some information may be out of date." : "Some results couldn’t load.";
  if (!searching) return "Overview updated.";
  const {tickets, requests} = parts.summary;
  return [requests && `${requests.total} matching requests`, tickets && `${tickets.total} matching tickets`].filter(Boolean).join(" · ");
}
