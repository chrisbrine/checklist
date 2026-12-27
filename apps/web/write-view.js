/*
 * Owner writes from the shared frontend: answer, snooze or cancel a Needs You request, post a ticket note and
 * message an agent session. Every submit intent keeps one command ID until Checklist gives a definite outcome,
 * so an explicit retry after a temporary or ambiguous failure resends the exact same command.
 */
import {button, el, note} from "./dom.js";
import {host, writeMethods} from "./host.js";
import {Lane} from "./loader.js";
import {AccessRequired, CapabilityRefused, ReadRefused, TemporaryReadFailure, writeText} from "./read.js";

const uuidFormat = /^[0-9a-f]{8}-[0-9a-f]{4}-[1-8][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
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
  return result.state === "answered" ? "Answer sent." : "Response recorded. The request is still pending.";
}

/** Plain browser ticket-note arguments only: never includes audience, mentions, files, correction or triage. */
export function plainTicketNoteArgs(taskId, body) {
  return {task_id: taskId, body};
}

/** Native request arguments bound to the request revision and form revision the owner saw. */
export function requestArgs(summary, extra = {}) {
  return {request_id: summary.id, expected_revision: Number(summary.revision), form_revision: Number(summary.form_revision), ...extra};
}

/** Page-memory drafts, form status and retained intents. Nothing is persisted. */
export class OwnerWrites {
  forms = new Map();
  #intents = new Map();
  #lane = new Lane();

  constructor(app) {
    this.app = app;
  }

  clear() {
    this.#lane.abort();
    this.forms.clear();
    this.#intents.clear();
  }

  form(key) {
    if (!this.forms.has(key)) this.forms.set(key, {draft: {}, busy: false, message: null, tone: null, retry: false});
    return this.forms.get(key);
  }

  /** True when the project's primary snapshot grants this browser action. */
  allowed(projectId, action) {
    const project = this.app.state.projects.find(item => item.id === projectId);
    return Boolean(project?.writable_actions?.includes(action));
  }

  /** The retained intent for `key` when it is the same command; otherwise a new intent with a new ID. */
  #intent(key, method, projectId, args) {
    const body = JSON.stringify(args);
    const known = this.#intents.get(key);
    if (known && known.method === method && known.projectId === projectId && known.body === body) return known;
    const intent = {method, projectId, args, body, commandId: commandId()};
    this.#intents.set(key, intent);
    return intent;
  }

  async #send(intent) {
    const path = `/v1/commands/${intent.method}`;
    return this.app.run(this.#lane, async signal => {
      const {method, projectId, args, commandId: id} = intent;
      const response = await host().write({method, projectId, args, commandId: id, csrf: this.app.session.csrfToken, signal});
      const text = await writeText(response, path);
      try {
        return host().decodeReceipt(this.app.core, text, {project_id: projectId, method, command_id: id});
      } catch {
        throw new TemporaryReadFailure("Unconfirmed Checklist receipt");
      }
    });
  }

  /**
   * Submit one owner command for form `key`. Resolves the decoded receipt on success and null otherwise;
   * `render()` repaints the form after each state change. An access refusal wipes the page instead.
   */
  async submit(key, method, projectId, args, render) {
    if (this.form(key).busy || !writeMethods.has(method)) return null;
    return this.#run(key, this.#intent(key, method, projectId, args), render);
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
    this.#intents.delete(key);
    Object.assign(this.form(key), {retry: false, message: null, tone: null});
  }

  async #run(key, intent, render) {
    const state = this.form(key);
    if (state.busy) return null;
    const {method, args} = intent;
    Object.assign(state, {busy: true, message: "Sending…", tone: "hint"});
    render();
    try {
      const receipt = await this.#send(intent);
      this.#intents.delete(key);
      Object.assign(state, {draft: {}, busy: false, retry: false, validation: false, tone: "done", message: receiptText(method, receipt.result, args)});
      return receipt;
    } catch (error) {
      if (error instanceof AccessRequired) return null;
      const {text, retry} = failure(error);
      if (!retry) this.#intents.delete(key);
      Object.assign(state, {busy: false, retry, tone: "warning", message: text});
      return null;
    } finally {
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
  const listeners = {input: event => {
    state.draft[field] = event.currentTarget.value;
    onInput?.(event.currentTarget.value, event.currentTarget);
  }};
  if (onKeydown) listeners.keydown = onKeydown;
  const input = el("textarea", {className: "field-input", attrs: {id, rows, disabled: state.busy}, data: {key: id},
    on: listeners});
  input.value = state.draft[field] ?? "";
  ref?.(input);
  return el("div", {className: "field"},
    el("label", {text: label, attrs: {for: id}}),
    hint ? el("p", {className: "hint", text: hint, attrs: {id: `${id}-hint`}}) : null,
    input);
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

/** Snooze or unsnooze, and a two-step cancel with an optional reason, for one pending request. */
export function requestControls(detail, ctx) {
  const {summary} = detail;
  const key = `request:${summary.project_id}:${summary.id}`;
  const unresolved = unresolvedNotice(`${key}:manage`, ctx);
  if (unresolved) return unresolved;
  const state = ctx.writes.form(`${key}:manage`);
  const buttons = [];
  let reason = null;
  if (ctx.can("human_request_snooze")) {
    const snoozed = summary.status === "snoozed";
    buttons.push(button(snoozed ? "Unsnooze" : "Snooze", () => ctx.snooze(!snoozed),
      {attrs: {disabled: state.busy}, data: {key: `${key}:snooze`}}));
  }
  if (ctx.can("human_request_cancel")) {
    buttons.push(...cancelButtons(state, key, ctx));
    if (state.draft.confirmCancel) reason = textArea(state, "reason", "Reason for canceling (optional)", {key: `${key}-cancel`, rows: 2});
  }
  if (!buttons.length) return null;
  return el("section", {className: "owner-form", attrs: {"aria-label": "Manage request"}},
    reason, el("div", {className: "form-actions"}, ...buttons), formStatus(state, `${key}:manage`));
}

function cancelButtons(state, key, ctx) {
  const confirm = value => () => {
    state.draft.confirmCancel = value;
    ctx.render();
  };
  if (!state.draft.confirmCancel) {
    return [button("Cancel request…", confirm(true), {attrs: {disabled: state.busy}, data: {key: `${key}:cancel`}})];
  }
  return [
    button("Cancel request", () => ctx.cancel((state.draft.reason ?? "").trim()),
      {className: "danger", attrs: {disabled: state.busy}, data: {key: `${key}:cancel-confirm`}}),
    button("Keep request", confirm(false), {attrs: {disabled: state.busy}, data: {key: `${key}:cancel`}}),
  ];
}

/** True when `status`/`snoozed` no longer matches an Open or Snoozed Needs You filter. */
function statusLeavesFilter(filter, status, snoozed) {
  if (filter === "open") return status !== "open" && (status !== "pending" || snoozed);
  if (filter === "snoozed") return status !== "snoozed" && (status !== "pending" || !snoozed);
  return false;
}

/** True when a Needs You request left the active Open/Snoozed queue and has no unconfirmed write. */
export function requestLeftInbox(app, view, status, snoozed = false) {
  if (app.state.surface !== "inbox" || view?.kind !== "request" || view.row?.kind === "media") return false;
  const base = `request:${view.project}:${view.id}`;
  if (app.writes.unresolved(`${base}:answer`) || app.writes.unresolved(`${base}:manage`)) return false;
  return statusLeavesFilter(app.state.inbox?.status || "open", status, snoozed);
}

/** The honest Mac-only notice for requests the browser must not answer. */
export function macOnly(text = "File uploads and protected approvals require the Mac app.") {
  return note(text, "notice");
}
