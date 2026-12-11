import {badge, el, facts, note, paragraphs} from "./dom.js";
import {record, when} from "./detail-view.js";
import {mediaCards, originalItem} from "./media-view.js";
import {scopedKey} from "./routes.js";

function requestKey(row) {
  return `request:${scopedKey(row.project_id, row.id)}`;
}

/** Needs You rows; selecting one opens its read-only form. */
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
    row.kind === "media" ? badge("Media review", "neutral") : null,
    el("span", {className: "meta", text: [ctx.projectName(row.project_id), when(row.created_at)].filter(Boolean).join(" · ")})))))];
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

/** A read-only Needs You request form with fields, answers and requested-file metadata. */
export function requestDetail(detail, ctx) {
  const {summary} = detail;
  return [
    note("Read-only. Owner responses from the browser arrive in a later release; answer in the Checklist app.", "notice"),
    facts([["Project", ctx.projectName(summary.project_id)], ["Status", summary.status], ["Blocking", summary.blocking ? "Yes" : "No"],
      ["Revision", summary.revision], ["Form revision", summary.form_revision], ["Ticket", summary.task_id], ["Created", when(summary.created_at)]]),
    detail.description ? paragraphs(detail.description) : null,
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
    note("Read-only. Record media decisions in the Checklist app.", "notice"),
    facts([["Project", ctx.projectName(row.project_id)], ["Status", row.status], ["Round", row.round_id], ["Target", row.target_id],
      ["Created", when(row.created_at)]]),
    el("h3", {text: "Originals"}),
    originals(row, media),
  ];
}
