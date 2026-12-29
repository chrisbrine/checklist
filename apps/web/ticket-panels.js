import {indexFileHandles} from "./detail-files.js";
import {Lane, failureText, interrupted, settledFailure} from "./loader.js";
import {paths} from "./routes.js";
import {openAdjacentTicket} from "./ticket-select.js";
import {ticketReads} from "./ticket-routes.js";

const extra = {
  sources: [ticketReads.ticketSources, "decodeTicketSources"],
  requests: [ticketReads.ticketRequests, "decodeTicketRequests"],
  earlierFiles: [ticketReads.earlierFiles, "decodeEarlierFiles"],
};

function readPath(view, id, cursor = null) {
  if (id === "health") return ticketReads.ticketHealth(view.project, view.id);
  if (extra[id]) return extra[id][0](view.project, view.id, cursor);
  return paths.section(view.project, view.id, id, cursor);
}

const work = ["health", "sources", "attempts", "review"];

export function panelPaths(view, segment) {
  const ids = ["requests"];
  if (segment === "work") ids.push(...work);
  if (segment === "files") ids.push("earlierFiles");
  return ids.map(id => readPath(view, id));
}

const handleRefreshes = new WeakMap();

async function drainHandles(pane, target, state) {
  while (state.applied < state.requested && pane.extras === target) {
    const gen = state.requested, {project, id} = pane.view ?? {};
    if (!project || !id) break;
    const reply = await pane.host.ask("handles", {project_id: project, task_id: id}).catch(() => null);
    if (pane.extras !== target) break;
    if (gen === state.requested && (reply || !target.handles)) {
      const {files, earlier, links} = indexFileHandles(reply);
      Object.assign(target, {handles: links, fileHandles: files, earlierHandles: earlier});
    }
    state.applied = gen;
  }
  state.running = null;
}

// A handle only exists after the native reader has seen the corresponding file or link.
// Serialized and monotonically fenced per target so out-of-order replies cannot clobber populated handles.
export async function refreshHandles(pane, signal) {
  if (!pane.host.can("handles") || signal?.aborted) return;
  const target = pane.extras;
  let state = handleRefreshes.get(target);
  if (!state) handleRefreshes.set(target, state = {requested: 0, applied: 0, running: null});
  state.requested += 1;
  state.running ??= drainHandles(pane, target, state);
  await state.running;
}

function panelError(error, extras, id, prev) {
  if (interrupted(error)) throw error;
  if ([400, 404].includes(error.status)) { extras[id] = null; return null; }
  extras[id] = {...prev, error: failureText(error)};
  return settledFailure(error) ? null : error;
}

async function readPanel(pane, id, signal, more = false) {
  const {view, extras} = pane;
  const scope = {project_id: view.project, parent_id: view.id};
  const reader = pane.app.reader;
  const prev = extras[id];
  const cursor = more ? prev?.next_cursor : null;
  const build = c => readPath(view, id, c);
  const decoder = extra[id]?.[1] ?? {health: "decodeTicketHealth", attempts: "decodeTicketAttempts", review: "decodeTicketReview"}[id];
  try {
    const result = id === "health" || (extra[id] && !cursor)
      ? await reader.json(build(null), decoder, scope, signal)
      : await reader.page(build, cursor, decoder, scope, signal);
    signal.throwIfAborted();
    const {data} = result;
    if (id === "health") extras.health = data.item;
    else extras[id] = cursor && !result.reset ? {...data, rows: [...prev.rows, ...data.rows]} : data;
    return null;
  } catch (error) {
    return panelError(error, extras, id, prev);
  }
}

async function loadPanelData(pane, kind, signal, syncHandles = true) {
  const ids = kind === "work" ? work : [kind === "files" ? "earlierFiles" : "requests"];
  const results = await Promise.all(ids.map(id => readPanel(pane, id, signal)));
  if (syncHandles && kind !== "work") await refreshHandles(pane, signal);
  return results.find(Boolean) ?? null;
}

async function moreRows(pane, id) {
  const key = "panel:" + id, lane = pane.lanes.get(key) ?? new Lane();
  pane.lanes.set(key, lane);
  const view = pane.view;
  try {
    const failure = await pane.app.run(lane, async signal => {
      const result = await readPanel(pane, id, signal, true);
      if (id === "earlierFiles") await refreshHandles(pane, signal);
      return result;
    });
    if (failure) pane.app.onFailed?.(failure, "detail");
    if (view === pane.view) pane.repaint();
  } catch (error) { if (!interrupted(error)) pane.app.onFailed?.(error, "detail"); }
}

function chooseSubmission(pane, id) {
  const {extras} = pane;
  if (extras.submission?.summary?.id === id || !extras.submissions?.rows.some(row => row.id === id)) return;
  extras.chosenSubmission = id;
  void pane.loadWork("select");
}

export function panelContext(pane, repaint) {
  const {extras, data} = pane, main = pane.app.main;
  const expanded = extras.expanded ??= new Set();
  return {
    ...pane.actions.filesPanelContext(), detail: data,
    fileHandles: extras.fileHandles, earlierHandles: extras.earlierHandles,
    health: extras.health, attempts: extras.attempts, sources: extras.sources, review: extras.review,
    onMove: main?.page?.kind === "tickets" && main.orderedTickets.length > 1 ? delta => openAdjacentTicket(main, delta) : null,
    expanded, onToggle: (key, show) => { if (show) expanded.add(key); else expanded.delete(key); repaint(); },
    onSelectSubmission: id => chooseSubmission(pane, id),
    onMoreAttempts: () => void moreRows(pane, "attempts"),
    onMoreReview: () => void moreRows(pane, "review"),
    onMoreSources: () => void moreRows(pane, "sources"),
    onMoreEarlierFiles: () => void moreRows(pane, "earlierFiles"),
    onMoreRequests: () => void moreRows(pane, "requests"),
    onError: () => pane.app.notify?.("Could not open that action. Refresh the ticket and try again."),
  };
}

function pickActiveSubmission(state, rows) {
  const chosen = rows.find(r => r.id === state.chosenSubmission);
  if (!chosen) state.chosenSubmission = null;
  const active = chosen ?? rows.find(r => r.is_current) ?? rows[0] ?? null;
  state.selectedSubmissionId = active?.id ?? null;
  if (!active || state.submission?.summary?.id !== active.id) state.submission = null;
  return active;
}

async function syncActiveSubmission(pane, rows, more, scope, signal, syncHandles = true) {
  const state = pane.extras, active = pickActiveSubmission(state, rows);
  if (!active || (more && state.submission)) return;
  const path = ticketReads.submissionDetail(scope.project_id, scope.parent_id, active.id);
  const detail = await pane.app.reader.json(path, "decodeSubmissionDetail", {...scope, object_id: active.id}, signal);
  signal.throwIfAborted();
  if (state.selectedSubmissionId !== active.id) return;
  state.submission = detail.data.item ?? null;
  if (syncHandles) await refreshHandles(pane, signal);
}

async function readSubmissions(pane, more, signal, syncHandles = true) {
  const {project, id} = pane.view, scope = {project_id: project, parent_id: id};
  const state = pane.extras;
  const prev = state.submissions ?? {rows: [], next: null};
  try {
    if (more === "select") {
      state.submissions = {...prev, status: "ready", error: null};
      await syncActiveSubmission(pane, prev.rows, true, scope, signal, syncHandles);
      return null;
    }
    const page = await pane.app.reader.page(cursor => ticketReads.submissions(project, id, cursor), more ? prev.next : null, "decodeSubmissions", scope, signal);
    signal.throwIfAborted();
    const rows = more && !page.reset ? [...prev.rows, ...page.data.rows] : page.data.rows;
    state.submissions = {rows, next: page.data.has_more ? page.data.next_cursor : null, status: "ready", error: null};
    await syncActiveSubmission(pane, rows, more, scope, signal, syncHandles);
    return null;
  } catch (error) {
    if (interrupted(error)) throw error;
    state.submissions = {...(state.submissions ?? prev), status: "error", error: failureText(error)};
    return settledFailure(error) ? null : error;
  }
}

export async function loadWorkSubmissions(pane, more, signal, syncHandles = true) {
  const [failure, secondary] = await Promise.all([
    readSubmissions(pane, more, signal, syncHandles),
    more ? null : loadPanelData(pane, "work", signal, syncHandles),
  ]);
  return failure ?? secondary;
}

export const loadOptionalTicketReads = loadPanelData;
