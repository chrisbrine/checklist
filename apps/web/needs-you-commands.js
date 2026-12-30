import {requestAlias} from "./desktop-restored.js";
/* What a browser may send about a request: the four commands of `OwnerWrites` and no other. The page of a desktop app has none of this, because the strip of the
 * app answers there. A command whose reply was lost keeps its exact Retry or Discard, whatever happened to the request since. */
import {button, el} from "./dom.js";
import {glyph} from "./glyphs.js";
import {textField} from "./needs-you-fields.js";
import {totalOf} from "./needs-you-files.js";
import {actionOf, browserActions, commandFor, isFileField, isOpen, missingLabels, quoted, rulesOf, valueTexts} from "./needs-you-model.js";
import {ownerAllowed} from "./owner-actions.js";
import {bindReferences} from "./needs-you-reference.js";
import {verifyAnswer} from "./needs-you-verification.js";
import {bindEvidence} from "./owner-request-files.js";
import {Popover, menuRow} from "./popover.js";
import {draftEvents, draftWarning, requestKey} from "./owner-drafts.js";
import {formStatus, unresolvedNotice} from "./write-view.js";

const modeWords = {
  clarification: {label: name => `Your question to ${name}`, send: "Send question"}, cannot_do: {label: () => "Why you cannot do this", send: "Send: cannot do"},
  cancel: {label: () => "Reason, if you like", send: "Cancel this request"},
};
const tooLong = "One text is too long. At most 16,000 characters fit into an answer.";
/** The server cannot prove the file of a protected request any more. A review has no such file, only what was submitted for it. */
const hasLostFile = detail => !detail.target && detail.summary.purpose !== "review" && !totalOf(detail, "submitted");
const needsVerification = (detail, action) => action === "answer" && (detail.summary.purpose === "review" || detail.target?.manifest_id);
const nameOf = summary => summary.requester ?? "the agent";

const keysOf = ({project_id: project, id}) => ({answer: `request:${project}:${id}:answer`, manage: `request:${project}:${id}:manage`});
/** Whether a command about this request is still on its way, or was sent and not confirmed. */
export const isUncertain = (writes, row) => Object.values(keysOf(row)).map(key => writes.forms.get(key)).some(form => form?.busy || form?.retry);

export class PageCommands {
  /** The owner pressed Send while something was missing. From then on the page says what. */
  isAsking = false;
  #checking = null;

  constructor(pane) {
    this.pane = pane;
    this.menu = new Popover({name: "options", label: "More", announce: text => pane.app.notify(text)}, () => this.#menuRows());
  }

  get writes() { return this.pane.app.writes; }
  get keys() { return keysOf(this.pane.row); }
  #stateOf(part) { return this.writes.forms.get(this.keys[part]); }
  get isBusy() { return Boolean(this.#checking && this.#checking === this.pane.detail) || !this.pane.host.hasStrip && ["answer", "manage"].some(part => this.#stateOf(part)?.busy); }

  get full() { return ownerAllowed(this.pane.app, this.pane.row.project_id); }
  can(action) { return !this.pane.host.hasStrip && browserActions(this.pane.detail, grant => this.writes.allowed(this.pane.row.project_id, grant), this.full).has(action); }
  get rules() { return rulesOf(this.pane.app.core, this.pane.detail, this.pane.draft.values); }

  /** Sends one answer or change, or says what is still missing and goes there. */
  async send(action) {
    const {pane, keys} = this, {detail} = pane;
    if (this.isBusy || pane.newer || !this.can(action)) return;
    const rules = this.rules, reason = rules.actions[action], {part, method, args} = commandFor(action, detail, rules.answers, pane.draft.note);
    if (reason) return this.#explain(rules, reason);
    if (this.full && method === "human_request_answer") {
      bindEvidence(pane, args);
      bindReferences(pane, args);
      if (needsVerification(detail, action) && !await this.#verify(args)) return;
    }
    if (this.writes.unresolved(keys[part])) return;
    const left = action === "partial" ? missingLabels(detail, rules.missing) : [];
    await this.#run(keys[part], action, left, render => this.writes.submit(keys[part], method, detail.summary.project_id, args, render));
  }

  async #verify(args) {
    const {pane} = this, {detail} = pane;
    this.#checking = detail;
    pane.draw();
    try { return await verifyAnswer(pane, args); }
    finally {
      if (this.#checking === detail) this.#checking = null;
      if (pane.detail === detail) pane.draw();
    }
  }

  #explain({missing}, reason) {
    const {pane} = this;
    this.isAsking = true;
    if (reason === "note") return pane.openNote();
    pane.draw();
    if (reason === "invalid") return pane.app.notify(tooLong);
    pane.showField(missing[0]?.field_id);
  }

  /** Sends a kept command once more, exactly as it was. */
  retry(key) {
    const intent = this.writes.unresolved(key);
    return intent ? this.#run(key, actionOf(intent), [], render => this.writes.retry(key, render)) : null;
  }

  async #run(key, action, left, send) {
    const {pane} = this, {row: {project_id, id}, page, app, key: request} = pane, told = page.receipt.expect({row: {project_id, id}, action, title: pane.summary.title, missing: left});
    const receipt = await send(() => { if (pane.key === request) pane.draw(); }), form = this.writes.forms.get(key);
    page.receipt.settle(told);
    if (!form) return; // The access ended, and with it this page.
    if (receipt) {
      void app.owner?.badge();
      this.isAsking = false;
      return page.recorded(told, receipt.result);
    }
    app.notify(form.message);
    if (!form.retry) await page.load("passive").catch(() => {}); // A definite refusal often means that the request changed.
  }

  /** The commands that were not confirmed, each with Retry and Discard. */
  notices(parts = ["answer", "manage"]) {
    const ctx = {writes: this.writes, render: () => this.pane.draw(), retry: key => this.retry(key)};
    return parts.map(part => unresolvedNotice(this.keys[part], ctx)).filter(Boolean);
  }

  #action(name, label, {press = () => void this.send(name), ...options} = {}) {
    return button(label, press, {className: "quiet-button", ...options, data: {key: `action:${name}`}});
  }

  #menuRows() {
    const {pane} = this, open = mode => () => { this.menu.close(); pane.setMode(mode); };
    return [this.can("cannot_do") ? menuRow({key: "more:cannot_do", title: "Cannot do…", isFirst: true}, open("cannot_do")) : null,
      this.can("cancel") ? menuRow({key: "more:cancel", title: "Cancel request…", isDanger: true}, open("cancel")) : null];
  }

  #moreButton() {
    if (!this.can("cannot_do") && !this.can("cancel")) return null;
    return el("button", {className: "quiet-button", attrs: {type: "button", "aria-label": "More", title: "More", "aria-haspopup": "dialog", popovertarget: ""}, data: {key: "action:more"}}, glyph("more"));
  }

  /** The page keeps its old button when it draws again, so the menu belongs to the one that stands there. */
  bindMenu(root) {
    const more = root.querySelector("[data-key='action:more']");
    if (more) this.menu.bind(more);
    else this.menu.close();
  }

  #sendButton(action, label, reason) {
    return button(this.isBusy ? "Sending…" : label, () => void this.send(action), {
      className: action === "cancel" ? "danger" : "primary", attrs: {"aria-disabled": reason || this.isBusy ? "true" : null, "aria-describedby": reason && this.isAsking ? "ask-missing" : null}, data: {key: `action:${action}`}});
  }

  #missingLine({missing, actions}) {
    if (actions.answer === "invalid") return el("p", {className: "ask-missing", text: tooLong, attrs: {id: "ask-missing"}});
    const labels = missingLabels(this.pane.detail, missing);
    if (!labels.length) return null;
    return el("p", {className: "ask-missing", attrs: {id: "ask-missing"}},
      button(`Still to answer: ${quoted(labels)}`, () => this.pane.showField(this.rules.missing[0]?.field_id), {className: "link", data: {key: "missing"}}));
  }

  /** What the owner can do with the answers of the form, first of all to send them. */
  #answerButtons({actions}, hasPart) {
    const {pane} = this;
    return [this.#sendButton("answer", "Send answer", actions.answer), hasPart && !actions.partial ? this.#action("partial", "Send part") : null,
      pane.hasNote ? null : this.#action("note", "Add a note", {press: () => pane.openNote()})];
  }

  #snoozeButton() {
    if (this.can("unsnooze")) return this.#action("unsnooze", "Back to open");
    return this.can("snooze") ? this.#action("snooze", "Snooze") : null;
  }

  /** The buttons below the form. Send answer keeps its place, and says what is missing when it cannot act yet. */
  answerBar() {
    const {pane, rules} = this, canSend = this.can("answer"), hasPart = canSend && rules.answers.length > 0 && rules.missing.length > 0, saysWhy = hasPart || rules.actions.answer === "invalid" || this.isAsking;
    return el("div", {className: "ask-bar", data: {item: "bar"}}, canSend && saysWhy ? this.#missingLine(rules) : null,
      el("div", {className: "ask-buttons"}, ...(canSend ? this.#answerButtons(rules, hasPart) : []), this.can("clarification") ? this.#action("question", "Ask a question…", {press: () => pane.setMode("clarification")}) : null,
        this.#snoozeButton(), this.#moreButton()),
      ...this.#warnings());
  }

  /** The other ways to answer take the place of the form. What was filled in goes along, so it stands here. */
  modePart() {
    const {pane} = this, {mode} = pane, {label, send} = modeWords[mode], {answers, actions} = this.rules, isCancel = mode === "cancel";
    const sent = answers.map(answer => this.#sentLine(answer));
    return el("section", {className: "ask-mode", attrs: {"aria-label": send}, data: {item: `mode:${mode}`}},
      noteField(pane, label(nameOf(pane.summary)), true),
      sent.length && !isCancel ? el("p", {className: "small quiet", text: `Also sent: ${sent.join(" · ")}`}) : null,
      el("div", {className: "ask-buttons"}, this.#sendButton(mode, send, actions[mode]), this.#action("back", isCancel ? "Keep the request" : "Back to the answer", {press: () => pane.setMode(null)})),
      ...this.#warnings());
  }

  #sentLine({question_id: id, text = null, option_ids: ids = [], result = null, custom_text: custom = null}) {
    const field = this.pane.field(id);
    return `${field.label} ${quoted(valueTexts({text, choice_ids: ids, result, custom_text: custom}, field))}`;
  }

  #warnings() {
    return ["answer", "manage"].map(part => ({state: this.#stateOf(part), key: this.keys[part]})).filter(({state}) => state?.tone === "warning" && !state.retry).map(({state, key}) => formStatus(state, key));
  }

  /** Why this browser cannot answer, in one sentence, or null. */
  get reason() {
    const {pane} = this, {detail} = pane;
    if (pane.host.hasStrip || !isOpen(detail.summary) || this.can("answer")) return null;
    if (this.full) return "Checklist has not made answering available for this request.";
    if (pane.isProtected && hasLostFile(detail)) return "The file of this request changed. Answer it in the Checklist desktop app.";
    if (pane.isProtected || detail.fields.some(isFileField)) return "Answer this in the Checklist desktop app.";
    return this.can("snooze") || this.can("unsnooze") || this.can("cancel") ? null : "This browser can read this request and not change it.";
  }
}

/** The one text beside the answers. Its label says what it is for. */
function noteField(pane, label, isLarge = false) {
  const draft = requestKey(pane.summary);
  const read = () => pane.draft.note;
  const area = textField("textarea", {className: isLarge ? "ask-text large" : "ask-text", attrs: {id: "ask-note", rows: isLarge ? 3 : 2, readonly: pane.commands.isBusy},
    data: {key: "note", draftKey: JSON.stringify(draft)}, on: draftEvents(draft, read, text => pane.writeNote(text), () => requestAlias(pane.detail))}, read);
  return el("div", {className: "ask-note"}, el("label", {text: label, attrs: {for: "ask-note"}}), area, draftWarning(draft));
}

/** The note that goes with an answer. When something was not checked, it is the reason. */
export function answerNote(pane) {
  const isUnchecked = pane.detail.fields.some(field => pane.draft.chosen(field.id).includes("not_checked"));
  return pane.hasNote || isUnchecked ? noteField(pane, isUnchecked ? "Why this was not checked" : `Note to ${nameOf(pane.summary)}`) : null;
}
