/* The rules and the words of the Needs You page. What is missing in a form, and which answers go along, comes from `requestState` of the shared core. */
import {requestArgs} from "./write-view.js";

const results = {
  approval: [["approved", "Approve"], ["changes_requested", "Changes requested"], ["declined", "Decline"], ["not_checked", "Not checked"]],
  check: [["passed", "Pass"], ["failed", "Fail"], ["declined", "Decline"], ["not_checked", "Not checked"]],
};
const resultWords = Object.fromEntries(Object.values(results).flat());
const fileKinds = new Set(["file", "directory", "either"]);

export const isFileField = field => fileKinds.has(field.kind);
export const isEqualText = (one, other) => String(one ?? "").replace(/\s+/g, " ").trim() === String(other ?? "").replace(/\s+/g, " ").trim();

/** The options of a question with their words. The agent can offer fewer results than there are. */
export function optionsOf(field) {
  if (field.kind === "choice") return field.options.map(({id, label}) => [id, label]);
  const offered = field.options.map(option => option.id);
  return (results[field.kind] ?? []).filter(([id]) => !offered.length || offered.includes(id));
}

export const isOpen = summary => summary.status === "open" || summary.status === "snoozed";
/** An older server says nothing about a protection. There a target that it can prove counts. */
export const isProtected = detail => detail.protected ?? Boolean(detail.target);

/** What the service accepts now. An older server does not say it. */
function offered(detail) {
  if (detail.actions) return detail.actions;
  if (!isOpen(detail.summary) || isProtected(detail)) return [];
  const change = [detail.summary.status === "snoozed" ? "unsnooze" : "snooze", "cancel"];
  return detail.summary.task_id ? ["answer", "partial", "clarification", "cannot_do", ...change] : change;
}

/** {form, missing, answers, actions}. The texts of the request and its history do not matter for it, and can be long. */
export function rulesOf(core, detail, values = {}) {
  const item = {...detail, description: "", answers: [], forms: detail.forms && [], actions: offered(detail)};
  return JSON.parse(core.requestState(JSON.stringify(item), JSON.stringify(values)));
}

const grants = {answer: "human_request_answer", partial: "human_request_answer", clarification: "human_request_answer", cannot_do: "human_request_answer",
  snooze: "human_request_snooze", unsnooze: "human_request_snooze", cancel: "human_request_cancel"};

/** What this browser may do with the request: the service offers it, the project grants it, and no file is asked for. A command that would be refused has no button. */
export function browserActions(detail, isGranted, filesAllowed = false) {
  const needsApp = !filesAllowed && detail.fields.some(isFileField);
  return new Set(offered(detail).filter(action => isGranted(grants[action]) && !(needsApp && grants[action] === "human_request_answer")));
}

/** The command for one press, bound to the revision and to the form that the owner saw. */
export function commandFor(action, detail, answers, note) {
  const {summary} = detail, words = note.trim();
  if (action === "cancel") return {part: "manage", method: grants.cancel, args: requestArgs(summary, words ? {reason: words} : {})};
  if (grants[action] === "human_request_snooze") return {part: "manage", method: grants.snooze, args: requestArgs(summary, {snoozed: action === "snooze"})};
  const isAnswer = action === "answer" || action === "partial";
  return {part: "answer", method: grants.answer, args: requestArgs(summary, {
    ...(detail.form_identity ? {form_identity: detail.form_identity} : {}), response: isAnswer ? "answered" : action, answers,
    ...(words ? {explanation: words} : {}), ...(action === "partial" ? {partial: true} : {}),
  })};
}

/** Which press a kept command came from. */
export function actionOf({method, args}) {
  if (method === grants.cancel) return "cancel";
  if (method === grants.snooze) return args.snoozed ? "snooze" : "unsnooze";
  return args.partial ? "partial" : args.response === "answered" ? "answer" : args.response;
}

/** The questions that still need something, by their words. */
export const missingLabels = (detail, missing) => [...new Set(missing.map(({field_id: id}) => detail.fields.find(field => field.id === id)?.label).filter(Boolean))];
export const quoted = labels => labels.map(label => `“${label}”`).join(", ");

const doneWords = {answer: "Answered", partial: "Part sent", snooze: "Snoozed", unsnooze: "Open again", cancel: "Canceled", cannot_do: "Sent: cannot do", clarification: "Question sent"};
/** Beside the request itself, where its state and its title stand too. */
const doneHere = {answer: "Answer recorded", snooze: "Snooze recorded", cancel: "Cancellation recorded"};

/** What was recorded, in one line. It names the request, unless that one is still open on the page (`isHere`). */
export function receiptText({action, title, missing}, isHere) {
  const done = isHere ? doneHere[action] ?? doneWords[action] : `${doneWords[action]} · ${title || "a request that you can no longer see"}`;
  return missing.length ? `${done}. Still to answer: ${quoted(missing)}` : done;
}

/** Whether a recorded command takes the request out of the list that the page shows. */
export function leaves(filter, {state, owner_snoozed: isSnoozed}) {
  if (filter === "open") return state !== "pending" || Boolean(isSnoozed);
  return filter === "snoozed" && (state !== "pending" || !isSnoozed);
}

function choiceWords(value, field) {
  const known = new Map((field?.options ?? []).map(({id, label}) => [id, label]));
  return value.choice_ids.map(id => known.get(id) ?? "A choice whose words were not kept");
}

/** What was answered to one question, in the words of its own form. An own answer stands in the field of before too, and is said once. */
export const valueTexts = (value, field) => [value.text, ...choiceWords(value, field), value.result && (field?.options?.find(option => option.id === value.result)?.label || resultWords[value.result]), value.custom_text === value.text ? null : value.custom_text].filter(Boolean);

const answerWords = {clarify: "Question to the agent", clarification: "Question to the agent", cannot_do: "Cannot do"};
export const answerWord = ({action, complete}) => answerWords[action] ?? (complete === false ? "Part of an answer" : "Answered");
/** What the words beside an answer are for. */
export const noteWord = ({action}) => (action === "cannot_do" ? "Reason" : answerWords[action] ? "Question" : "Note");

const deliveries = {held: "Held", relayed: "Relayed", refused: "Refused", expired: "Expired", delivery_uncertain: "Delivery uncertain",
  not_delivered_binding_stale: "Connection changed", definitively_refused: "Refused", quarantined: "Earlier connection", saved_for_pickup: "Saved for pickup", queued: "Queued", acknowledged: "Acknowledged", addressed: "Addressed", delivered: "Delivered"};
/** Only a recorded acknowledgment counts as one, so no two of these words stand for each other. */
export const deliveryWord = state => deliveries[state] ?? "Delivery unavailable";

export const purposeOf = row => row.purpose ?? (row.task_id ? "question" : "notice");
/** What a row says about its kind. A question is the usual one. */
export const kindWords = {review: "Review", notice: "Notice"};

const withheldWords = {files: "the files of this ticket", ticket: "the ticket", requester: "who asked", recipients: "who received the answer"};
/** What the access of this reader does not include. `names` is empty when the reply is complete, and missing when an older server answered. */
export function withheldText(names, only) {
  const parts = (names ?? []).filter(name => only.includes(name)).map(name => withheldWords[name]);
  return parts.length ? `Your access does not include ${parts.join(" and ")}.` : null;
}

/** "24 December, 9:10 AM", with the year when it is another one. */
export function dateText(value, now = new Date()) {
  const date = new Date(value ?? "");
  if (Number.isNaN(date.getTime())) return null;
  return date.toLocaleString(undefined, {day: "numeric", month: "long", hour: "numeric", minute: "2-digit", ...(date.getFullYear() === now.getFullYear() ? {} : {year: "numeric"})});
}

const units = ["bytes", "KB", "MB", "GB"];
/** A size as one reads it. The server writes it as a decimal text. */
export function sizeText(size) {
  if (size === null || size === undefined) return null;
  let value = Number(size), at = 0;
  while (value >= 1000 && at < units.length - 1) [value, at] = [value / 1000, at + 1];
  return `${value.toLocaleString(undefined, {maximumFractionDigits: value < 10 && at ? 1 : 0})} ${units[at]}`;
}
