import {badge, button, el, facts, note, paragraphs} from "./dom.js";
import {record, when} from "./detail-view.js";
import {inboxToolbar} from "./filters-view.js";
import {nextCursor} from "./loader.js";
import {downloadLink, mediaCards, originalItem, takePieces, unavailableText} from "./media-view.js";
import {scopedKey} from "./routes.js";
import {formStatus, macOnly, requestArgs, requestControls, textArea, unresolvedNotice} from "./write-view.js";

const resultChoices = {
  approval: [["approved", "Approve"], ["changes_requested", "Request changes"], ["declined", "Decline"], ["not_checked", "Not checked"]],
  check: [["passed", "Passed"], ["failed", "Failed"], ["declined", "Declined"], ["not_checked", "Not checked"]],
};
const answerKinds = new Set(["text", "choice", "approval", "check"]);

function requestKey(row) {
  return `request:${scopedKey(row.project_id, row.id)}`;
}

/** Needs You rows; selecting one opens its detail. */
export function requestRows(page, ctx) {
  if (!page.rows.length) return [note("Nothing needs you in this view.")];
  return [el("ul", {className: "rows"}, ...page.rows.map(row => el("li", {},
    el("button", {
      className: "row request",
      attrs: {type: "button", "aria-current": ctx.selected === requestKey(row) ? "true" : null},
      data: {key: requestKey(row)},
      on: {click: event => ctx.onSelect(row, event.currentTarget)},
    },
    el("span", {className: "title", text: row.title}),
    badge(row.status, row.status === "open" ? "review" : "neutral"),
    row.blocking ? badge("Blocking", "blocked") : null,
    el("span", {className: "meta", text: [ctx.projectName(row.project_id), when(row.created_at)].filter(Boolean).join(" · ")})))))];
}

/** The Needs You page: owner requests with their filters. */
export function inboxPage(data, app) {
  return {
    toolbar: inboxToolbar(app.state.inbox, app.state.projects, data, filters => app.filterInbox(filters)),
    nodes: requestRows(data, app.listContext()), next: nextCursor("inbox", data),
    status: `${data.open_count} open · ${data.snoozed_count} snoozed · ${data.answered_count} answered`,
  };
}

const suggested = {accepted: "Accept", changes_requested: "Changes requested", needs_look: "Needs look"};

/** What an agent suggests. It is free text and advice, never a decision. */
function suggestion(given) {
  if (!given) return null;
  return el("div", {className: "take-advice"},
    el("p", {}, badge(`Suggested: ${suggested[given.disposition] ?? given.disposition}`, given.disposition === "accepted" ? "ready" : "review"),
      el("span", {className: "hint", text: ` ${given.source === "check" ? "From checks by" : "By"} the agent that prepared this round. This is advice, not a decision.`})),
    given.note ? el("p", {className: "take-note", text: given.note}) : null);
}

/** The pictures of a take, each in its own place or why it has none, and the files that only the details have. */
function pictures(row, key, app) {
  const {main, others, rest} = takePieces(row, app.media(row.project_id).selector), more = [...others, ...rest].map(file => file.label), rate = row.review?.frame_rate;
  if (!main.length && !more.length) return [note(row.originals ? "No originals are available for this review target." : unavailableText, "warning")];
  const pieces = main.map(({file, label}) => ({label, name: file.label, src: file.reason ? null : file.src, reason: file.reason, video: file.kind === "video",
    help: () => downloadLink(file)}));
  // Alone, an earlier take would look like the new one.
  if (row.review && main.every(({file}) => file.reference)) pieces.unshift({label: "New take", name: "", src: null, reason: "This item came without a separate file of the new take."});
  const slot = [key, row.target_id, rate, ...pieces.flatMap(piece => [piece.label, piece.src ?? piece.name])].join("|");
  return [app.deck.slot(slot, pieces, {rate, name: row.title}),
    more.length ? note(`More in the details: ${more.join(", ")}`, "hint") : null];
}

function takeCard(row, app, ctx) {
  const key = requestKey(row);
  return el("li", {className: "take-card"},
    el("div", {className: "take-head"},
      button(row.title, event => ctx.onSelect(row, event.currentTarget), {className: "link title", data: {key},
        attrs: {"aria-current": ctx.selected === key ? "true" : null}}),
      el("span", {className: "meta", text: [ctx.projectName(row.project_id), when(row.created_at)].filter(Boolean).join(" · ")})),
    ...pictures(row, key, app), suggestion(row.review?.suggestion));
}

/** Stops or plays every take of the page. A card has its own button too. */
function takesToolbar(deck) {
  const words = () => (deck.paused ? "Play all takes" : "Pause all takes");
  return el("div", {className: "toolbar"}, button(words(), event => {
    deck.pause(!deck.paused);
    event.currentTarget.textContent = words();
  }, {data: {key: "takes:pause"}}));
}

/** The Media review page: every take that waits for an owner decision plays in its card. */
export function mediaPage(data, app) {
  const ctx = app.listContext(), rows = data.rows;
  return {
    toolbar: rows.length ? takesToolbar(app.deck) : null,
    nodes: rows.length ? [note("Watch the takes here. Decide in the Checklist Mac app: open the project, then Media review.", "notice"),
      el("ul", {className: "takes"}, ...rows.map(row => takeCard(row, app, ctx)))] : [note("No media is waiting for your review.")],
    next: nextCursor("media", data), status: `${data.open_count} waiting`,
  };
}

function fieldItem(field) {
  const flags = [field.required ? "Required" : "Optional", field.multiple ? "multiple values" : null,
    field.allow_custom ? "custom values allowed" : null].filter(Boolean).join(", ");
  return el("li", {className: "record"},
    el("div", {className: "record-head"}, el("span", {className: "record-title", text: field.label}), badge(field.kind, "neutral")),
    note(flags, "hint"),
    field.options.length ? el("ul", {className: "choices"}, ...field.options.map(option => el("li", {text: option.label}))) : null);
}

function valueText(value, fields) {
  const field = fields.find(item => item.id === value.field_id);
  const labels = value.choice_ids.map(id => field?.options.find(option => option.id === id)?.label ?? id);
  const files = value.files.map(file => [file.display_name, file.size && `${file.size} bytes`, file.sha256 && `SHA-256 ${file.sha256}`]
    .filter(Boolean).join(", "));
  return [field?.label ?? value.field_id, [value.text, ...labels, ...files].filter(Boolean).join("; ") || "No value"];
}

function answerItem(answer, fields) {
  return record({
    title: `Answer · ${when(answer.created_at)}`,
    badges: [badge(answer.origin === "owner_verified" ? "Owner verified" : "Legacy answer", "neutral")],
    pairs: [["Form revision", answer.form_revision], ...answer.values.map(value => valueText(value, fields))],
  });
}

/** True when this request belongs to a ticket and every field is a plain question the browser may answer. */
export function browserAnswerable(detail) {
  return Boolean(detail.summary.task_id) && !detail.target && detail.fields.every(field => answerKinds.has(field.kind));
}

function choiceAnswer(field, draft) {
  const custom = field.allow_custom ? (draft[`${field.id}:custom`] ?? "").trim() : "";
  const optionIds = !field.multiple && custom ? [] : (draft[field.id] ?? []);
  if (!optionIds.length && !custom) return null;
  return {question_id: field.id, option_ids: optionIds, ...(custom ? {custom_text: custom} : {})};
}

function fieldAnswer(field, draft) {
  if (field.kind === "text") return (draft[field.id] ?? "").trim() ? {question_id: field.id, text: draft[field.id]} : null;
  if (field.kind === "choice") return choiceAnswer(field, draft);
  return draft[field.id] ? {question_id: field.id, result: draft[field.id]} : null;
}

/** Native `human_request_answer` arguments from the draft, or the labels still missing. */
export function answerArgs(detail, draft) {
  const {summary} = detail;
  const answers = [];
  const missing = [];
  for (const field of detail.fields) {
    const answer = fieldAnswer(field, draft);
    if (answer) answers.push(answer);
    else if (field.required) missing.push(field.label);
  }
  const explanation = (draft.explanation ?? "").trim();
  if (!explanation && answers.some(answer => answer.result === "not_checked")) missing.push("Explanation for Not checked");
  if (missing.length) return {missing};
  return {args: requestArgs(summary, {answers, ...(explanation ? {explanation} : {})})};
}

function label(field) {
  return field.required ? `${field.label} (required)` : field.label;
}

/** Choice selections are an option ID list; approval and check results are one result string. */
function selection(field, draft) {
  return field.kind === "choice" ? (draft[field.id] ?? []) : [draft[field.id]].filter(Boolean);
}

function choiceInput(state, field, key, [value, text], onSelect) {
  const id = `${key}-${field.id}-${value}`;
  const multiple = field.kind === "choice" && field.multiple;
  const checked = selection(field, state.draft).includes(value);
  const change = event => {
    const kept = multiple ? selection(field, state.draft).filter(item => item !== value) : [];
    const next = event.currentTarget.checked ? [...kept, value] : kept;
    state.draft[field.id] = field.kind === "choice" ? next : (next[0] ?? null);
    onSelect(Boolean(event.currentTarget.checked));
  };
  const input = el("input", {attrs: {type: multiple ? "checkbox" : "radio", id, name: `${key}-${field.id}`, value,
    checked, disabled: state.busy}, data: {key: id}, on: {change}});
  input.checked = checked;
  return {input, row: el("div", {className: "choice"}, input, el("label", {text, attrs: {for: id}}))};
}

function uncheckRadios(radios) {
  for (const radio of radios) {
    radio.checked = false;
    radio.removeAttribute?.("checked");
    if (radio.attrs) delete radio.attrs.checked;
  }
}

function optionField(state, field, key, onChange) {
  const choices = field.kind === "choice" ? field.options.map(option => [option.id, option.label]) : resultChoices[field.kind];
  const singleCustom = field.kind === "choice" && !field.multiple && field.allow_custom;
  const radios = [];
  let customInput = null;
  const rows = choices.map(choice => {
    const item = choiceInput(state, field, key, choice, checked => {
      if (singleCustom && checked) {
        state.draft[`${field.id}:custom`] = "";
        if (customInput) customInput.value = "";
      }
      onChange();
    });
    radios.push(item.input);
    return item.row;
  });
  const custom = field.kind === "choice" && field.allow_custom ? textArea(state, `${field.id}:custom`, "Other answer (optional)", {
    key, rows: 1, ref: node => { customInput = node; },
    onInput: value => {
      if (singleCustom && value.trim()) {
        state.draft[field.id] = [];
        uncheckRadios(radios);
      }
      onChange();
    },
  }) : null;
  return el("fieldset", {className: "field"}, el("legend", {text: label(field)}), ...rows, custom);
}

function fieldInput(state, field, key, onChange) {
  if (field.kind === "text") return textArea(state, field.id, label(field), {key, onInput: onChange});
  return optionField(state, field, key, onChange);
}

/** The browser answer form: one accessible input per question, an explanation and a guarded submit. */
export function answerForm(detail, ctx) {
  const key = `request:${detail.summary.project_id}:${detail.summary.id}:answer`;
  const unresolved = unresolvedNotice(key, ctx);
  if (unresolved) return unresolved;
  const state = ctx.writes.form(key);
  const status = formStatus(state, key);
  const syncValidation = () => {
    if (!state.validation) return;
    const {missing} = answerArgs(detail, state.draft);
    if (!missing?.length) {
      Object.assign(state, {validation: false, tone: null, message: null});
      if (status) { status.textContent = ""; status.hidden = true; }
      return;
    }
    state.message = `Answer the required questions first: ${missing.join("; ")}.`;
    if (status) status.textContent = state.message;
  };
  const submit = event => {
    event.preventDefault();
    const {args, missing} = answerArgs(detail, state.draft);
    if (args) { state.validation = false; return ctx.answer(args); }
    Object.assign(state, {validation: true, tone: "warning", message: `Answer the required questions first: ${missing.join("; ")}.`});
    return ctx.render();
  };
  return el("form", {className: "owner-form", attrs: {"aria-label": "Answer this request", novalidate: true}, on: {submit}},
    el("h3", {text: "Your answer"}),
    ...detail.fields.map(field => fieldInput(state, field, key, syncValidation)),
    textArea(state, "explanation", "Explanation (optional; required for Not checked)", {key, onInput: syncValidation}),
    el("div", {className: "form-actions"},
      el("button", {className: "primary", text: state.busy ? "Sending…" : "Send answer",
        attrs: {type: "submit", disabled: state.busy}, data: {key: `${key}:submit`}})),
    status);
}

/**
 * After the request closed: any unconfirmed action of this page (its exact retry recovers the receipt),
 * otherwise the confirmation left by the write that closed it.
 */
function closedStatus(detail, ctx) {
  const key = `request:${detail.summary.project_id}:${detail.summary.id}`;
  const forms = [`${key}:answer`, `${key}:manage`];
  const unresolved = forms.map(name => unresolvedNotice(name, ctx)).filter(Boolean);
  if (unresolved.length) return unresolved;
  const done = forms.map(name => ctx.writes.forms.get(name)).find(state => state?.tone === "done");
  return [done ? formStatus(done, key) : null];
}

/**
 * For a request whose detail no longer exists: each unconfirmed action of this page with its exact Retry and
 * Discard, otherwise the outcome a confirmed retry recorded. `ctx` is {writes, render, retry(formKey)}.
 */
export function missingRequestNotices(project, id, ctx) {
  return [`request:${project}:${id}:answer`, `request:${project}:${id}:manage`].map(formKey => {
    const done = ctx.writes.forms.get(formKey);
    return unresolvedNotice(formKey, ctx) ?? (done?.tone === "done" ? formStatus(done, formKey) : null);
  }).filter(Boolean);
}

/** The answer slot under the normal rules: ticketless notices cannot be answered; otherwise check grant and form. */
function eligibleAnswer(detail, ctx) {
  if (!detail.summary.task_id || !ctx.can("human_request_answer")) return null;
  return browserAnswerable(detail) ? answerForm(detail, ctx) : macOnly();
}

/**
 * Owner actions for a request. An unconfirmed action of this page always keeps its Retry/Discard choice, even
 * after a refresh revokes the grant, binds a target or adds a field the browser cannot answer; only the other
 * slot follows the eligibility rules.
 */
function ownerActions(detail, ctx) {
  const key = `request:${detail.summary.project_id}:${detail.summary.id}`;
  const unresolvedAnswer = unresolvedNotice(`${key}:answer`, ctx);
  const unresolvedManage = unresolvedNotice(`${key}:manage`, ctx);
  if (!["open", "snoozed"].includes(detail.summary.status)) return closedStatus(detail, ctx);
  if (unresolvedAnswer || unresolvedManage) {
    return [unresolvedAnswer ?? eligibleAnswer(detail, ctx), unresolvedManage ?? (detail.target ? null : requestControls(detail, ctx))];
  }
  const relevant = detail.summary.task_id
    ? ["human_request_answer", "human_request_snooze", "human_request_cancel"]
    : ["human_request_snooze", "human_request_cancel"];
  const any = relevant.some(action => ctx.can(action));
  if (!any) return [note("Read-only. This browser session cannot change this request; use the Checklist app.", "notice")];
  if (detail.target) return [macOnly()];
  return [eligibleAnswer(detail, ctx), requestControls(detail, ctx)];
}

/** A Needs You request: facts, owner actions the project grants, the form and earlier answers. */
export function requestDetail(detail, ctx) {
  const {summary} = detail;
  return [
    facts([["Project", ctx.projectName(summary.project_id)], ["Status", summary.status], ["Blocking", summary.blocking ? "Yes" : "No"],
      ["Revision", summary.revision], ["Form revision", summary.form_revision], ["Ticket", summary.task_id], ["Created", when(summary.created_at)]]),
    detail.description ? paragraphs(detail.description) : null,
    ...ownerActions(detail, ctx),
    el("h3", {text: "Form"}),
    detail.fields.length ? el("ul", {className: "records"}, ...detail.fields.map(fieldItem)) : note("This request has no form fields.", "hint"),
    el("h3", {text: "Answers"}),
    detail.answers.length ? el("ul", {className: "records"}, ...detail.answers.map(answer => answerItem(answer, detail.fields)))
      : note("No answers yet.", "hint"),
    detail.target ? facts([["Target manifest", detail.target.manifest_id], ["Target attachment", detail.target.attachment_id],
      ["Target SHA-256", detail.target.sha256]]) : null,
  ];
}

function originals(row, media) {
  const items = (row.originals ?? []).map(original => originalItem(row, original, media.selector));
  if (!items.length) return note("No originals are available for this review target.", "hint");
  const cards = mediaCards(items, media);
  return el("ul", {className: "records"}, ...items.map((item, index) => record({
    title: item.label,
    pairs: [["Type", item.mime ?? "Unknown type"], ["Size", item.size ? `${item.size} bytes` : null], ["Version", item.version],
      ["SHA-256", item.sha256]],
    children: [cards[index]],
  })));
}

/** A media review target: read-only facts plus its verified originals for inspection and comparison. */
export function mediaSummary(row, ctx, media) {
  return [
    note("Read-only. Decide in the Checklist Mac app: open the project, then Media review.", "notice"),
    facts([["Project", ctx.projectName(row.project_id)], ["Status", row.status], ["Round", row.round_id], ["Target", row.target_id],
      ["Created", when(row.created_at)]]),
    el("h3", {text: "Originals"}),
    originals(row, media),
  ];
}
