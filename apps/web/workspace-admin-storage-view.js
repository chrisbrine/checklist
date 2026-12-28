import {button, el, heading, note} from "./dom.js";

// Only the named Storage controls have a presentation. All effects use the
// desk's current snapshot. Even the selected backup is an opaque row handle.
const labels = new Map(Object.entries({
  back: "Back", refresh: "Refresh", create_backup: "Back up now…", save_retention: "Save retention…",
  preview_prune: "Review retained backups…", preview_incomplete: "Inspect incomplete backups…",
  apply_prune: "Prune reviewed backups…", retire_incomplete: "Retire reviewed backups…",
  pin_backup: "Pin backup…", unpin_backup: "Unpin backup…", retire_protection: "Retire protection…",
  preview_restore: "Preview restore…", prepare_restore: "Prepare isolated copy…",
  export_backup: "Export from backup…", export_project: "Export project…", save_export: "Save export…",
  open_ticket: "Open ticket", open_request: "Open request", open_note: "Open note", dismiss_warning: "Dismiss alert…",
  save_archive: "Save archive rule…", save_cleanup: "Save cleanup rule…", check_files: "Check required files",
  check_catalog: "Check historical catalogs", record_missing: "Record missing…", load_receipts: "Cleanup receipts",
  load_jobs: "Archive jobs", cancel_job: "Cancel remaining cleanup…", retry_job: "Retry cleanup…",
  undo_archive: "Undo archive…", check_operation: "Check progress", retry_original: "Retry original change…",
  previous_page: "Previous", next_page: "Next", more_files: "More files", more_receipts: "More receipts",
  more_results: "More results", show_items: "Items", show_objects: "Objects", show_cache: "Source build cache",
  show_history: "Retention history", show_projects: "Project storage", select_export: "Choose export project",
}));

const editors = new Map([
  ["edit_retention", [["keep", "Verified backups to keep"]]],
  ["edit_archive", [
    ["preset", "On archive", {clean_large_managed_on_archive: "Clean large originals", keep_originals: "Keep originals"}],
    ["threshold", "Large original threshold"], ["budget", "Retained budget"], ["unit", "Size unit", {bytes: "Bytes", mib: "MiB"}],
  ]],
  ["edit_cleanup", [
    ["done", "Delete managed evidence after Done", "check"],
    ["purge", "Purge unchanged Done and Canceled tickets", "check"], ["days", "Days to keep closed tickets"],
  ]],
]);
const selections = new Set(["select_backup", "select_project", "select_missing", "select_job", "select_receipt"]);
const primary = new Set(["create_backup", "prepare_restore", "check_operation", "save_export"]);
const destructive = new Set(["apply_prune", "retire_incomplete", "record_missing", "retire_protection"]);

function field([name, title, options], group, limit) {
  const value = group.values[name], attrs = {name}, data = {key: group.editor + "-" + name};
  let input;
  if (options === "check") {
    input = el("input", {attrs: {...attrs, type: "checkbox", checked: value === "true"}, data});
    return el("label", {className: "field check"}, input, title);
  }
  if (options) {
    input = el("select", {attrs, data}, ...Object.entries(options).map(([key, text]) =>
      el("option", {attrs: {value: key, selected: key === value}, text})));
  } else {
    input = el("input", {attrs: {...attrs, type: "text", required: true, inputmode: "numeric",
      pattern: "[0-9]+", maxlength: limit, value, autocomplete: "off"}, data});
  }
  return el("label", {className: "field"}, title, input);
}

const unitName = unit => unit === "mib" ? "MiB" : "bytes";

function unitConflict(current, draft, apply) {
  const {unit} = draft.edits;
  const {threshold, budget} = current;
  const describe = sizes => sizes.threshold + " / " + sizes.budget + " " + unitName(sizes.unit);
  const mine = {...draft.sizes, unit};
  const message = "Threshold / budget changed. Current values are " + describe(current) +
    ". You chose " + describe(mine) + ".";
  const choose = (label, key, values) => button(label, () => apply(values), {data: {key}});
  const different = current.unit !== unit;
  return el("div", {className: "storage-conflict toolbar", data: {conflict: "unit"}, attrs: {role: "group", "aria-label": message}},
    el("span", {text: message}),
    choose("Use current", "current-unit", {threshold, budget, unit: current.unit}),
    choose("Use my amounts", different ? "restore-unit" : "keep-unit", mine),
    different && choose("Use current numbers in " + unitName(unit), "keep-unit", {threshold, budget, unit}));
}

function conflictText([key, title, options], values, draft) {
  const current = values[key];
  if (draft.units[key]) {
    return title + " is now " + current + " " + unitName(values.unit) + ". You entered " +
      draft.edits[key] + " " + unitName(draft.units[key]) + ".";
  }
  const label = options === "check" ? (current === "true" ? "On" : "Off") : options?.[current] ?? current;
  return title + " changed to “" + label + "”.";
}

function conflict(spec, values, draft, form, update) {
  const [key] = spec, current = values[key];
  const input = form.elements.namedItem(key);
  const useCurrent = () => {
    if (input.type === "checkbox") input.checked = current === "true";
    else input.value = current;
    update(input);
    input.focus();
  };
  const message = conflictText(spec, values, draft);
  const keep = draft.units[key] ? "Use my number in the selected unit" : "Keep my edit";
  return el("div", {className: "storage-conflict toolbar", data: {conflict: key}, attrs: {role: "group", "aria-label": message}},
    el("span", {text: message}),
    button("Use current", useCurrent, {data: {key: "current-" + key}}),
    button(keep, () => { update(input); input.focus(); }, {data: {key: "keep-" + key}}));
}

function editor(group, {snapshot, local, change, propose}) {
  const fields = editors.get(group.editor), limits = snapshot.drafts[group.editor];
  if (!fields || !limits || !fields.every(([name]) => limits[name])) return null;
  const draft = local.get(group.editor);
  const shown = {...group, values: {...group.values, ...draft?.edits}};
  const save = group.editor.replace("edit_", "save_");
  function update(input) {
    if (!fields.some(([key]) => key === input.name)) return;
    form.querySelector('[data-conflict="' + input.name + '"]')?.remove();
    change(group.editor, {[input.name]: input.type === "checkbox" ? String(input.checked) : input.value});
    const unit = form.querySelector('[data-conflict="unit"]');
    if (unit) unit.replaceWith(unitConflict(group.values, draft, chooseSizes));
  }
  function chooseSizes(sizes) {
    for (const [key, value] of Object.entries(sizes)) {
      form.elements.namedItem(key).value = value;
      form.querySelector('[data-conflict="' + key + '"]')?.remove();
    }
    change(group.editor, sizes);
    form.elements.namedItem("unit").focus();
  }
  const form = el("form", {className: "storage-edit", on: {
    submit(event) {
      event.preventDefault();
      if (group.actions.includes(save)) propose(save);
    },
    input: event => update(event.target),
  }}, ...fields.map(spec => field(spec, shown, limits[spec[0]])));
  for (const spec of fields) {
    if (!draft?.conflicts.has(spec[0])) continue;
    form.append(spec[0] === "unit" ? unitConflict(group.values, draft, chooseSizes) :
      conflict(spec, group.values, draft, form, update));
  }
  if (group.actions.includes(save) && snapshot.proposals.includes(save)) {
    form.append(el("button", {text: labels.get(save), attrs: {type: "submit"}, data: {key: save}}));
  }
  return form;
}

function action(name, ui) {
  if (!labels.has(name) || !ui.snapshot.proposals.includes(name)) return null;
  const tone = primary.has(name) ? "primary" : destructive.has(name) ? "danger" : "";
  return button(labels.get(name), () => ui.propose(name), {data: {key: name, tone}});
}

function rows(group, ui) {
  const name = group.selection;
  const select = selections.has(name) && ui.snapshot.drafts[name]?.ref;
  return el("ul", {className: "storage-rows"}, ...group.rows.map(row => {
    const text = [el("strong", {text: row.title}), el("span", {className: "small", text: row.detail})];
    const selectable = select && row.ref && new TextEncoder().encode(row.ref).length <= select;
    const control = selectable ? el("button", {attrs: {type: "button"}, data: {key: row.ref},
      on: {click: () => ui.select(name, row.ref)}}, ...text) : el("div", {}, ...text);
    return el("li", {}, control);
  }));
}

function section(group, ui) {
  const actions = group.actions.filter(key => !["back", "refresh", "save_retention", "save_cleanup", "save_archive"].includes(key))
    .map(name => action(name, ui)).filter(Boolean);
  return el("section", {data: {tone: group.tone ?? ""}},
    heading(2, group.title), group.detail && note(group.detail, "small"),
    group.facts.length > 0 && el("dl", {}, ...group.facts.map(({label, value}) =>
      el("div", {}, el("dt", {text: label}), el("dd", {text: value})))),
    group.rows.length > 0 && rows(group, ui), editor(group, ui),
    actions.length > 0 && el("div", {className: "toolbar"}, ...actions));
}

export function storageView(ui) {
  const {title, groups} = ui.snapshot.display;
  return [
    el("header", {}, action("back", ui), heading(1, title, "storage-title"), action("refresh", ui)),
    ...(groups.length ? groups.map(group => section(group, ui)) : [note("No storage details available.")]),
  ];
}
