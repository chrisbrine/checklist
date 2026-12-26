import {AccessRequired, CursorReset} from "./read.js";
import {groupPage, overviewRows, summaryPage} from "./workspace-overview-model.js";

/** Take the entire selection before starting either read. The adapter owns the selector and decoding. */
export async function overviewRead(read, signal, {project, allowed, group, cursor, text, visit}) {
  const base = project ? {project_id: project} : {};
  const parts = {};
  async function part(name, query, decode) {
    try {
      const data = await read({...base, ...query}, signal);
      signal.throwIfAborted();
      parts[name] = decode(data);
    } catch (error) {
      if (error instanceof CursorReset || error instanceof AccessRequired) throw error;
      parts.failed = true;
    }
  }
  if (group) {
    const since = group === "completed_since" ? {since: visit.since} : {};
    await part("group", {surface: group, limit: 50, cursor, ...since}, data => groupPage(data, group, allowed));
  } else {
    await Promise.all([
      part("summary", {surface: "summary", text, cursor, limit: 25}, data => summaryPage(data, allowed)),
      !text && part("overview", {surface: "overview", since: visit.since}, data => overviewRows(data, allowed)),
    ]);
  }
  return parts;
}

export async function requestRead(read, row, signal) {
  const reply = await read({surface: "request", project_id: row.project_id, id: row.id}, signal);
  signal.throwIfAborted();
  const {summary, description} = reply.item;
  if (summary.id === row.id && summary.project_id === row.project_id && summary.kind === row.kind) {
    return {summary: {title: summary.title, status: summary.status}, description};
  }
  return null;
}

export function resultMessage(parts, searching) {
  if (parts.failed) return "Some results couldn’t load.";
  if (!searching) return "Overview updated.";
  const {tickets, requests} = parts.summary;
  return [requests && `${requests.total} matching requests`, tickets && `${tickets.total} matching tickets`].filter(Boolean).join(" · ");
}
