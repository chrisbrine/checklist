/* Shared by the card, inspector and group actions. Owner text stays in
 * the current workspace. Only the installation can settle another window. */
import {button, el} from "./dom.js";
import {ownerAllowed} from "./owner-actions.js";
import {issueDecision, observeDecision, refusal} from "./owner-media-receipts.js";
import {check} from "./owner-media-snapshot.js";
import {commandId} from "./write-view.js";

const desks = new WeakMap();
const pending = "Decision pending. Checklist could not confirm whether it arrived.";
const outcomes = {
  unchanged: "Decision pending. The review is unchanged. You can retry the original decision.",
  pending,
  expired: "The server received your last decision. Its receipt expired. Check the current decision before acting again.",
  deleted: "The round was deleted. The server did not receive your last decision.",
  changed: "The review changed. Your last decision never arrived.",
  applied: "Decision recorded.",
};

function records(app) {
  const key = app?.state ?? app;
  if (!desks.has(key)) desks.set(key, new Map());
  return desks.get(key);
}

export function mediaState(app, row) {
  const {project_id, round_id, id} = row;
  const key = JSON.stringify([project_id, round_id, id]);
  const entries = records(app);
  if (!entries.has(key)) entries.set(key, {project_id, round_id, id, title: row.title, draft: {}, attempted: new WeakSet(), message: ""});
  return entries.get(key);
}

export function omission(app, row, resume) {
  if (!app) return "";
  const state = mediaState(app, row);
  if (state.sent || state.busy || (state.group && state.group !== resume)) return "Decision pending";
  return state.draft.note?.trim() || state.draft.winner_id ? "Unsent draft" : "";
}

export function groupProgress(app, operation, chunk) {
  if (!app) return;
  let changed = false;
  for (const {item_id} of chunk.items) {
    const key = JSON.stringify([operation.project_id, operation.round_id, item_id]);
    const state = records(app).get(key);
    if (!state) continue;
    if (chunk.state === "uncommitted") {
      changed = true;
      state.group = operation.id;
      state.message = "Decision pending. Open Group receipts to check this part.";
    } else if (state.group === operation.id) {
      changed = true;
      state.group = null;
      state.message = chunk.state === "committed" ? outcomes.applied : "See Group receipts for this decision.";
    }
  }
  if (changed) repaint(app);
}

export function editChoice(state, field, value) {
  state.draft = {...state.draft, [field]: value};
}

function finish(state, result) {
  const {sent} = state;
  state.message = result.state === "failed" ? refusal(result.code) : outcomes[result.state];
  state.retry = result.state === "unchanged";
  if (state.retry || result.state === "pending") return;
  state.sent = null;
  if (result.state !== "applied") return;
  for (const [key, signed] of Object.entries(sent.draft)) {
    if (state.draft[key] === signed) delete state.draft[key];
  }
}

function repaint(app) {
  if (app.main?.page?.kind === "rounds") app.main.render("passive");
}

function refresh(app) {
  const reads = [app.main?.load("passive"), app.owner?.badge()];
  if (app.detail?.view) reads.push(app.detail.load("passive"));
  void Promise.allSettled(reads);
}

async function transmit(app, state) {
  const result = await issueDecision(app, state.sent).catch(() => ({state: "pending"}));
  finish(state, result);
  if (result.state !== "applied") throw new Error(state.message);
  return result.receipt;
}

export async function sendDecision(work, basis, method, args) {
  const {app} = work, {item} = basis;
  if (!app?.state) return work.send(method, item.project_id, args);
  const state = mediaState(app, item);
  if (state.sent || state.busy || state.group) throw new Error(pending);
  if (state.attempted.has(work)) throw new Error(state.message + " Close this form and check the current item.");
  check(work.canSend(method, item.project_id, args));
  state.attempted.add(work);
  const draft = {};
  if (args.note && args.note === state.draft.note?.trim()) draft.note = state.draft.note;
  const advised = args.suggestion_id && item.suggestions.find(s => s.id === args.suggestion_id)?.winner_id;
  const winner = args.winner_id || advised;
  if (winner && winner === state.draft.winner_id) draft.winner_id = winner;
  state.busy = true;
  state.sent = {projectId: item.project_id, commandId: commandId(), method, args: structuredClone(args), draft};
  try {
    return await transmit(app, state);
  } finally {
    state.busy = false;
    repaint(app);
  }
}

async function checkedRetry(app, sent) {
  const result = await issueDecision(app, sent);
  if (["failed", "pending"].includes(result.state)) return observeDecision(app, sent);
  return result;
}

export async function reconcileDecision(app, state, retry = false) {
  if (state.busy || !state.sent || !ownerAllowed(app, state.project_id)) return;
  const workspace = app.state;
  state.busy = true;
  try {
    const result = await observeDecision(app, state.sent);
    if (workspace !== app.state || !ownerAllowed(app, state.project_id)) return;
    if (result.state === "unchanged" && retry) {
      // Revalidate even when a button was enabled by a previous receipt check.
      finish(state, await checkedRetry(app, state.sent));
    } else finish(state, result);
  } catch {
    state.message = pending;
    state.retry = false;
  } finally {
    state.busy = false;
    if (workspace === app.state) {
      repaint(app);
      if (!state.sent) refresh(app);
    }
  }
}

export function followDecisions(app, project) {
  for (const [key, state] of records(app)) {
    if (!ownerAllowed(app, state.project_id)) records(app).delete(key);
    else if (state.sent && (!project || state.project_id === project)) void reconcileDecision(app, state);
  }
}

export function decisionStatus(app, state) {
  if (!state.sent && !state.message) return null;
  const act = retry => () => void reconcileDecision(app, state, retry);
  return el("div", {className: "links", attrs: {role: "status"}},
    el("span", {text: state.busy ? "Checking decision…" : state.message || pending}),
    state.sent ? button("Check receipt", act(false), {attrs: {disabled: state.busy}}) : null,
    state.sent && state.retry ? button("Retry original decision", act(true), {attrs: {disabled: state.busy}}) : null);
}

export function otherDecisions(app, rounds) {
  const results = [];
  for (const state of records(app).values()) {
    if (state.project_id !== rounds.project || !(state.sent || state.message)) continue;
    if (rounds.view === "cards" && rounds.rows.some(item => item.round_id === state.round_id && item.id === state.id)) continue;
    results.push(el("section", {}, el("strong", {text: state.title}), decisionStatus(app, state)));
  }
  return results;
}
