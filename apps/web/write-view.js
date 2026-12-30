/*
 * Owner writes from the shared frontend: answer, snooze or cancel a Needs You request, post a ticket note and
 * message an agent session. Every submit intent keeps one command ID until Checklist gives a definite outcome,
 * so an explicit retry after a temporary or ambiguous failure resends the exact same command.
 */
import {button, el, note} from "./dom.js";
import {applicationFetch, host, isOwnerCommandMethod} from "./host.js";
import {composerKey, confirmDrafts, draftEvents, draftSnapshot, draftWarning} from "./owner-drafts.js";
import {Lane} from "./loader.js";
import {AccessRequired, CapabilityRefused, ReadRefused, TemporaryReadFailure, readBoundedBytes, writeText} from "./read.js";

const uuidFormat = /^[0-9a-f]{8}-[0-9a-f]{4}-[1-8][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const waitLimit = 6;
const waitBytes = 4 * 1024 * 1024;
const codedWait = new Set([400, 404, 409, 410, 412, 413, 422, 428]);
const waitDecoder = new TextDecoder("utf-8", {fatal: true});
export const browserDesktopNotice = "Everything else is changed in the Checklist desktop app.";

const codeText = {
  REVISION_CONFLICT: "This item changed since you opened it. Review the latest version, then try again.",
  REQUEST_CHANGED: "This request changed since you opened it. Review the latest version, then try again.",
  STALE_REVISION: "This item changed since you opened it. Review the latest version, then try again.",
  ANSWER_INCOMPLETE: "Some required answers are missing. Complete them and try again.",
  INVALID_INPUT: "Checklist did not accept this input. Check the form and try again.",
  NOT_FOUND: "This item is no longer available.",
  REQUEST_CLOSED: "This request is no longer pending.",
};

/** A canonical, non-nil version 4 UUID for one submit intent. */
export function commandId() {
  const id = globalThis.crypto.randomUUID().toLowerCase();
  if (!uuidFormat.test(id)) throw new Error("Invalid command ID");
  return id;
}

/** Plain-language form feedback for a failed write: {text, retry}. `retry` keeps the command ID. */
export function failure(error) {
  if (error instanceof CapabilityRefused) {
    return {text: "This browser session is not allowed to make this change in this project. Your draft is kept.", retry: false};
  }
  if (error instanceof ReadRefused) {
    if (error.status === 413) return {text: "This is too long for Checklist. Shorten it and try again.", retry: false};
    const known = codeText[error.code] ?? (error.status === 404 ? codeText.NOT_FOUND : null);
    return {text: known ?? `Checklist did not accept this change (${error.code ?? error.status}).`, retry: false};
  }
  // 429, 5xx, network failure, timeout or an unconfirmed receipt: the outcome is unknown.
  return {text: "Checklist could not confirm this change. Try again; the retry is safe and cannot apply it twice.", retry: true};
}

function deliveryText(result) {
  const states = (result.deliveries ?? []).map(delivery => delivery.state);
  if (states.includes("queued") || result.delivery_status === "queued") {
    return "Message queued for pickup. The agent has not acknowledged it yet.";
  }
  return "Message saved. It waits for pickup; the agent has not acknowledged it.";
}

/** What a decoded receipt confirms, without claiming more than the server recorded. */
export function receiptText(method, result, args) {
  if (method === "message_send") return args.task_id ? "Note saved to the ticket history." : deliveryText(result);
  if (method === "human_request_cancel") return "Request canceled.";
  if (method === "human_request_snooze") return result.owner_snoozed ? "Request snoozed." : "Request is back in Needs You.";
  if (method === "human_request_answer") {
    return result.state === "answered" ? "Answer sent." : "Response recorded. The request is still pending.";
  }
  return "Change saved.";
}

/** Plain browser ticket-note arguments only: never includes audience, mentions, files, correction or triage. */
export function plainTicketNoteArgs(taskId, body) {
  return {task_id: taskId, body};
}

/** Native request arguments bound to the request revision and form revision the owner saw. */
export function requestArgs(summary, extra = {}) {
  return {request_id: summary.id, expected_revision: Number(summary.revision), form_revision: Number(summary.form_revision), ...extra};
}

function waitTarget(operationId, projectId) {
  const query = new URLSearchParams(projectId == null ? {wait_seconds: "10"} : {project_id: projectId, wait_seconds: "10"});
  return `/v1/operations/${encodeURIComponent(operationId)}/wait` + "?" + query;
}

function matchesWaitScope(waited, intent, operationId) {
  if (!waited || typeof waited !== "object" || waited.command_id !== intent.commandId) return false;
  if (waited.operation_id != null && waited.operation_id !== operationId) return false;
  const scope = waited.reconciliation ?? {};
  return [["command_id", intent.commandId], ["operation_id", operationId],
    ["method", intent.method], ["project_id", intent.projectId]]
    .every(([key, value]) => scope[key] == null || scope[key] === value);
}

async function parseWaitJson(response, signal) {
  const type = response.headers.get("content-type")?.split(";", 1)[0].trim().toLowerCase();
  if (type !== "application/json") { void response.body?.cancel?.().catch?.(() => {}); return null; }
  try {
    return JSON.parse(waitDecoder.decode(await readBoundedBytes(response, waitBytes, signal)));
  } catch (error) {
    signal?.throwIfAborted();
    if (error?.name === "AbortError") throw error;
    return null;
  }
}

function resolveWaitSuccess(waited, receipt, intent, operationId) {
  if (!matchesWaitScope(waited, intent, operationId)) throw new TemporaryReadFailure("Unconfirmed Checklist receipt");
  if (waited.command_outcome === "succeeded" && waited.data !== undefined) {
    return {...receipt, status: "succeeded", result: waited.data};
  }
  if ((waited.command_outcome === "accepted" || waited.command_outcome === "running") && waited.wait?.finished === false) {
    return null;
  }
  throw new TemporaryReadFailure("Unconfirmed Checklist receipt");
}

function resolveWaitRefusal(status, waited, intent, operationId) {
  const verified = matchesWaitScope(waited, intent, operationId);
  const code = typeof waited?.error?.code === "string" ? waited.error.code : null;
  if (status === 403) {
    if (code === "CAPABILITY_FORBIDDEN") throw new CapabilityRefused();
    if (verified && waited.command_outcome === "rejected" && code) throw new ReadRefused(403, code);
    throw new AccessRequired();
  }
  if (codedWait.has(status) && verified && code &&
      (waited.command_outcome === "rejected" || waited.command_outcome === "not_committed")) {
    throw new ReadRefused(status, code);
  }
  throw new TemporaryReadFailure("Unconfirmed Checklist receipt");
}

async function waitStep(path, receipt, intent, operationId, signal) {
  const response = await host().fetch(path, {...applicationFetch, signal});
  signal?.throwIfAborted();
  const {status} = response;
  if (status === 401) { void response.body?.cancel?.().catch?.(() => {}); throw new AccessRequired(); }
  if (status === 429 || status >= 500) { void response.body?.cancel?.().catch?.(() => {}); throw new TemporaryReadFailure(); }
  const waited = await parseWaitJson(response, signal);
  return status === 200 ? resolveWaitSuccess(waited, receipt, intent, operationId)
    : resolveWaitRefusal(status, waited, intent, operationId);
}

/** Page-memory drafts, form status and retained intents. Nothing is persisted. */
export class OwnerWrites {
  forms = new Map();
  #intents = new Map();
  #lanes = new Map();

  constructor(app) {
    this.app = app;
  }

  clear() {
    for (const lane of this.#lanes.values()) lane.abort();
    this.#lanes.clear();
    this.forms.clear();
    this.#intents.clear();
  }

  form(key) {
    if (!this.forms.has(key)) this.forms.set(key, {draft: {}, busy: false, message: null, tone: null, retry: false});
    return this.forms.get(key);
  }

  /** True when the project's primary snapshot grants this owner action (or `"*"` full owner parity). */
  allowed(projectId, action) {
    const row = this.app.state.projects.find(item => item.id === projectId);
    const actions = row?.writable_actions;
    const caps = host().capabilities;
    if (caps?.readOnly || caps?.actions?.length === 0) return false;
    if (row && caps?.chrome === "app" && caps.actions?.includes("*")) return true;
    return Boolean(actions?.includes("*") || actions?.includes(action));
  }

  /** The retained intent for `key` when it is the same command; otherwise a new intent with a new ID. */
  #intent(key, method, projectId, args, path, reservedId) {
    const body = JSON.stringify(args);
    const known = this.#intents.get(key);
    if (known && (known.path ?? null) === path && known.method === method && known.projectId === projectId && known.body === body) return known;
    const intent = {method, projectId, args, body, ...(path ? {path} : {}), commandId: reservedId ?? commandId()};
    intent.snapshot = draftSnapshot(intent, key, this.form(key).draft.body);
    this.#intents.set(key, intent);
    return intent;
  }

  async #wait(key, receipt, intent, lane) {
    const operationId = receipt.result?.id ?? receipt.operation_id;
    if (typeof operationId !== "string" || !uuidFormat.test(operationId)) {
      throw new TemporaryReadFailure("Unconfirmed Checklist receipt");
    }
    const path = waitTarget(operationId, intent.projectId);
    for (let attempt = 0; attempt < waitLimit; attempt += 1) {
      if (this.#lanes.get(key) !== lane) throw new DOMException("Aborted", "AbortError");
      const done = await this.app.run(lane, signal => waitStep(path, receipt, intent, operationId, signal));
      if (done) return done;
    }
    throw new TemporaryReadFailure("Operation still in progress");
  }

  async #send(key, intent, lane) {
    const path = intent.path ?? `/v1/commands/${intent.method}`;
    const receipt = await this.app.run(lane, async signal => {
      const {method, projectId, args, commandId: id} = intent;
      const request = {projectId, args, commandId: id, csrf: this.app.session.csrfToken, signal};
      const response = await (intent.path ? host().httpWrite({...request, path}) : host().write({...request, method}));
      const text = await writeText(response, path, signal);
      try {
        const scope = projectId == null ? {method, command_id: id} : {project_id: projectId, method, command_id: id};
        return host().decodeReceipt(this.app.core, text, scope);
      } catch {
        throw new TemporaryReadFailure("Unconfirmed Checklist receipt");
      }
    });
    if (!receipt.status || receipt.status === "succeeded") return receipt;
    if (receipt.status === "queued" || receipt.status === "running") return this.#wait(key, receipt, intent, lane);
    throw new TemporaryReadFailure("Unconfirmed Checklist receipt");
  }

  /**
   * Submit one owner command for form `key`. Resolves the decoded receipt on success and null otherwise;
   * `render()` repaints the form after each state change. An access refusal wipes the page instead.
   */
  async submit(key, method, projectId, args, render, path = null, reservedId) {
    if (reservedId !== undefined && (method !== "media_bulk_apply" || path || !uuidFormat.test(reservedId))) {
      throw new Error("Invalid reserved command.");
    }
    if (this.form(key).busy || (!path && !isOwnerCommandMethod(method))) return null;
    return this.#run(key, this.#intent(key, method, projectId, args, path, reservedId), render);
  }

  /** The retained intent for form `key` whose outcome Checklist has not confirmed, or null. */
  unresolved(key) {
    const intent = this.#intents.get(key);
    return intent && this.forms.get(key)?.retry ? intent : null;
  }

  /** Resend the exact unresolved intent for `key` (same command ID, project, method and arguments). */
  async retry(key, render) {
    const intent = this.unresolved(key);
    return intent ? this.#run(key, intent, render) : null;
  }

  /** Forget the unresolved intent for `key` at the owner's request; the next action is a new command. */
  discard(key) {
    this.#lanes.get(key)?.abort();
    this.#lanes.delete(key);
    this.#intents.delete(key);
    Object.assign(this.form(key), {retry: false, message: null, tone: null});
  }

  async #run(key, intent, render) {
    const state = this.form(key);
    if (state.busy) return null;
    const {method, args} = intent;
    Object.assign(state, {busy: true, message: "Sending…", tone: "hint"});
    render();
    const lane = new Lane();
    this.#lanes.set(key, lane);
    try {
      const receipt = await this.#send(key, intent, lane);
      this.#intents.delete(key);
      const newer = method === "message_send" && intent.snapshot.length && state.draft.body !== intent.snapshot[0][1];
      Object.assign(state, {draft: newer ? state.draft : {}, busy: false, retry: false, validation: false, tone: "done", message: receiptText(method, receipt.result, args)});
      confirmDrafts(intent, key);
      return receipt;
    } catch (error) {
      if (error instanceof AccessRequired || error?.name === "AbortError") return null;
      const {text, retry} = failure(error);
      if (retry) this.app.owner?.refreshAdmission?.();
      if (!retry) this.#intents.delete(key);
      Object.assign(state, {busy: false, retry, tone: "warning", message: text});
      return null;
    } finally {
      if (this.#lanes.get(key) === lane) this.#lanes.delete(key);
      state.busy = false;
      if (this.forms.get(key) === state) render();
    }
  }
}

/** The polite live status line under a form. */
export function formStatus(state, key) {
  if (!state.message) return null;
  return el("p", {className: `form-status ${state.tone ?? ""}`.trim(), text: state.message,
    attrs: {role: state.tone === "warning" ? "alert" : "status"}, data: {key: `${key}:status`}});
}

/** A labeled textarea whose value lives in the form draft, so re-renders keep it. */
export function textArea(state, field, label, {key, rows = 3, hint, onInput, onKeydown, ref} = {}) {
  const id = `${key}-${field}`;
  const draftKey = composerKey(key);
  const listeners = draftEvents(draftKey, () => state.draft[field], (text, input) => {
    state.draft[field] = text;
    input.value = text;
    onInput?.(text, input);
  });
  if (onKeydown) listeners.keydown = onKeydown;
  const input = el("textarea", {className: "field-input", attrs: {id, rows, disabled: state.busy}, data: {key: id, draftKey: JSON.stringify(draftKey)},
    on: listeners});
  input.value = state.draft[field] ?? "";
  ref?.(input);
  return el("div", {className: "field"},
    el("label", {text: label, attrs: {for: id}}),
    hint ? el("p", {className: "hint", text: hint, attrs: {id: `${id}-hint`}}) : null,
    input, draftWarning(draftKey));
}

/**
 * A note or message composer: trimmed non-empty body, draft kept on any failure, cleared on success.
 * `ctx` is {key, label, action, writes, send(body) -> Promise<receipt|null>}.
 */
export function composer(ctx) {
  if (ctx.retry) {
    const unresolved = unresolvedNotice(ctx.key, ctx);
    if (unresolved) return unresolved;
  }
  const state = ctx.writes.form(ctx.key);
  const submit = async event => {
    event.preventDefault();
    const body = (state.draft.body ?? "").trim();
    if (!body) {
      Object.assign(state, {tone: "warning", message: "Write something before sending."});
      return ctx.render();
    }
    await ctx.send(body);
    return ctx.render();
  };
  const onKeydown = event => {
    if ((event.metaKey || event.ctrlKey) && event.key === "Enter" && !state.busy) void submit(event);
  };
  return el("form", {className: "owner-form", attrs: {"aria-label": ctx.label, novalidate: true}, on: {submit}},
    textArea(state, "body", ctx.label, {key: ctx.key, rows: 4, onKeydown}),
    el("div", {className: "form-actions"},
      el("button", {className: "primary", text: state.busy ? "Sending…" : ctx.action,
        attrs: {type: "submit", disabled: state.busy}, data: {key: `${ctx.key}:submit`}})),
    formStatus(state, ctx.key),
    ctx.desktopNote ? el("p", {className: "small quiet notes-browser-hint", text: ctx.desktopNote}) : null);
}

function actionName({method, args}) {
  if (method === "human_request_snooze") return args.snoozed ? "snooze" : "unsnooze";
  return {human_request_answer: "answer", human_request_cancel: "cancel",
    message_send: args.task_id ? "note" : "message"}[method] ?? "change";
}

/**
 * The explicit choice for an unconfirmed request action, shown in place of its controls: resend the exact
 * retained command to check its receipt, or discard it to act on the refreshed request. A passive refresh
 * never rebuilds its arguments or allocates a new command ID. `ctx` is {writes, render, retry(formKey)}.
 */
export function unresolvedNotice(formKey, ctx) {
  const intent = ctx.writes.unresolved(formKey);
  if (!intent) return null;
  const state = ctx.writes.form(formKey);
  const name = actionName(intent);
  const discard = () => {
    ctx.writes.discard(formKey);
    ctx.render();
  };
  return el("section", {className: "owner-form unresolved", attrs: {"aria-label": `Unconfirmed ${name}`}, data: {key: `${formKey}:unresolved`}},
    note(`Previous ${name} was not confirmed. Retry the exact request to check its receipt, or discard to start a new action.`, "notice"),
    el("div", {className: "form-actions"},
      button(state.busy ? "Checking…" : "Retry exact request", () => ctx.retry(formKey),
        {className: "primary", attrs: {disabled: state.busy}, data: {key: `${formKey}:retry`}}),
      button("Discard", discard, {attrs: {disabled: state.busy}, data: {key: `${formKey}:discard`}})),
    formStatus(state, formKey));
}

/** Forget owner request drafts matching `isLost`, keeping any active or retrying command intact. */
export function dropRequestDrafts(writes, isLost) {
  for (const [key, form] of writes.forms) {
    if (!key.startsWith("request:") || !isLost(key)) continue;
    if (form.busy || form.retry) form.draft = {};
    else writes.forms.delete(key);
  }
}

/** Forget request drafts belonging to projects no longer visible to this reader. */
export function dropLostDrafts({writes, state}) {
  const kept = state.projects.map(({id}) => `request:${id}:`);
  dropRequestDrafts(writes, key => !kept.some(start => key.startsWith(start)));
}
