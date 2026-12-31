import {button, el, note} from "./dom.js";
import {ownerAllowed} from "./owner-actions.js";
import {field, required} from "./owner-dialog.js";
import {paths} from "./routes.js";
import {captureKinds} from "./ticket-preferences.js";

const starters = {
  bug: {reproduction: "Steps to reproduce", expected: "Expected result", actual: "Actual result"},
  playtest: {build: "Build", platform: "Platform", clip: "Clip"},
};

export const starterFields = Object.entries(starters).flatMap(([kind, labels]) =>
  Object.entries(labels).map(([key, label]) => field(key, label, kind === "bug" ? "area" : "text")));

export function captureInput({project: _, ...input}) {
  const fields = {};
  for (const {name} of starterFields) {
    if (input[name] && Object.hasOwn(starters[input.kind] ?? {}, name)) fields[name] = input[name];
    delete input[name];
  }
  if (Object.keys(fields).length) input.starter_fields = fields;
  return input;
}

const pageSize = 50;
const writable = app => app.state.projects.filter(p => !p.archived && ownerAllowed(app, p.id));

export function projectField(app, selected, limit = Infinity) {
  const rows = writable(app);
  const current = rows.find(p => p.id === selected) ?? rows[0];
  const page = rows.slice(0, limit);
  if (current && !page.includes(current)) page.push(current);
  return required("project", "Project", page.map(p => [p.id, p.name]), current?.id);
}

// Session.bootstrap already follows every projects cursor and verifies grants.
// Page the resulting authorized list without fetching or granting projects twice.
function projectPages(app, project) {
  const seen = new Set([...project.options].map(option => option.value));
  const remaining = writable(app).filter(row => !seen.has(row.id));
  function appendPage() {
    for (const {name, id} of remaining.splice(0, pageSize)) project.add(new Option(name, id));
    more.hidden = !remaining.length;
  }
  const more = button("Load more projects", () => { appendPage(); project.focus(); });
  if (remaining.length) project.closest("label").after(more);
  return id => {
    if (!remaining.some(row => row.id === id)) return;
    while (![...project.options].some(option => option.value === id)) appendPage();
  };
}

function starterControls(form) {
  const {kind, brief} = form.elements;
  let settings, selection = "";
  const hint = note("", "hint");
  kind.after(hint);
  function draw() {
    const labels = starters[kind.value] ?? {};
    for (const {name} of starterFields) {
      const input = form.elements.namedItem(name);
      input.closest("label").hidden = input.disabled = !Object.hasOwn(labels, name);
    }
    const tips = settings?.starter_overrides?.find(row => row.kind === kind.value);
    brief.placeholder = tips?.brief_hint ?? "";
    hint.textContent = [tips?.brief_hint, tips?.outcome_hint].filter(Boolean).join(" · ");
  }
  kind.addEventListener("change", () => { selection = kind.value; draw(); });
  function configure(defaults, restored) {
    settings = defaults;
    if (restored !== undefined) selection = restored;
    const value = selection || defaults?.default_kind || "work";
    const available = defaults?.enabled_kinds ?? captureKinds;
    kind.replaceChildren(...available.map(key => new Option(key, key)));
    kind.value = value;
    kind.required = true;
    draw();
  }
  return configure;
}

function epicPages(form, work) {
  const {project, epic_id: input} = form.elements;
  const manual = el("details", {className: "capture-epic"}, el("summary", {text: "Enter a key or create an Epic"}));
  const choices = el("select", {attrs: {"aria-label": "Choose an Epic"}});
  const picker = el("label", {className: "owner-field"}, el("span", {text: "Epic *"}), choices);
  const more = button("Load more Epics", () => void load());
  const status = note("", "hint");
  const keyField = input.closest("label");
  keyField.before(el("div", {className: "capture-choices"}, picker, more, status, manual));
  manual.append(keyField);
  input.addEventListener("invalid", () => {
    manual.open = true;
    status.textContent = "Choose an Epic or enter its key.";
  });
  function select(id) {
    input.value = id;
    input.dispatchEvent(new Event("input", {bubbles: true}));
  }
  choices.onchange = () => { select(choices.value); status.textContent = ""; };
  input.oninput = () => { choices.value = input.value; };
  let cursor, turn = 0;
  async function load() {
    const id = project.value, generation = ++turn;
    more.disabled = true;
    status.textContent = "Loading Epics…";
    try {
      const data = await work.part("epics").page(paths.epics(id, cursor));
      if (turn !== generation || id !== project.value) return;
      for (const row of data.rows) {
        if (!row.archived && row.project_id === id) choices.add(new Option(row.title, row.id));
      }
      cursor = data.next_cursor;
      more.hidden = !cursor;
      more.textContent = "Load more Epics";
      choices.value = input.value;
      if (input.value && !choices.value) manual.open = true;
      status.textContent = "";
    } catch {
      if (turn !== generation) return;
      manual.open = true;
      more.hidden = false;
      more.textContent = "Retry loading Epics";
      status.textContent = "Could not load Epics. Retry or enter an Epic key.";
    } finally { if (turn === generation) more.disabled = false; }
  }
  return {
    reset() {
      cursor = null;
      manual.open = Boolean(form.elements.new_epic_name?.value);
      more.hidden = true;
      choices.replaceChildren(new Option("Choose an Epic", ""));
      void load();
    },
    created(row, name) {
      choices.add(new Option(row.name ?? name, row.id));
      select(row.id);
      status.textContent = "";
    },
  };
}

function inlineEpic(form, work, pages) {
  const {project, epic_id} = form.elements;
  const name = el("input", {attrs: {name: "new_epic_name", "aria-label": "New Epic name", placeholder: "New Epic name"}});
  const feedback = el("span", {attrs: {role: "status"}});
  const submit = form.querySelector('[type="submit"]');
  let index = 0;
  const create = button("Create Epic", async () => {
    const title = name.value.trim(), id = project.value;
    if (!title) { feedback.textContent = "Enter an Epic name."; return name.focus(); }
    const writer = work.part("epic-" + index);
    submit.disabled = create.disabled = project.disabled = name.disabled = true;
    try {
      const {result} = await writer.send("epic_create", id, {name: title});
      if (!result.id || result.project_id !== id || id !== project.value) throw new Error("Check the new Epic before continuing.");
      index++;
      name.value = "";
      pages.created(result, title);
      feedback.textContent = title + " selected.";
    } catch (error) { feedback.textContent = error.message; }
    finally {
      const retry = writer.locked && !writer.completed.size;
      create.textContent = retry ? "Retry creating Epic" : "Create Epic";
      submit.disabled = project.disabled = name.disabled = retry;
      create.disabled = false;
    }
  });
  name.onkeydown = event => {
    if (event.key === "Enter" && !event.metaKey && !event.ctrlKey) { event.preventDefault(); create.click(); }
  };
  project.addEventListener("change", () => { name.value = feedback.textContent = ""; });
  epic_id.closest("label").after(el("div", {className: "owner-strip"}, name, create, feedback));
}

export function captureChoices(app, form, work) {
  const {project} = form.elements;
  const include = projectPages(app, project);
  const configure = starterControls(form), pages = epicPages(form, work);
  const warning = note("", "hint");
  project.after(warning);
  inlineEpic(form, work, pages);
  let turn = 0, defaultsReady;
  function reset(restored = "") {
    const id = project.value, generation = ++turn;
    const defaults = app.state.projects.find(row => row.id === id)?.capture_defaults;
    configure(defaults, restored);
    pages.reset();
    warning.textContent = "";
    defaultsReady = work.part("defaults").readFresh("project_settings_get", {project_id: id}).then(settings => {
      if (turn === generation && project.value === id && settings.capture_defaults) configure(settings.capture_defaults);
    }).catch(() => {
      if (turn === generation) warning.textContent = "Could not refresh ticket defaults. Check the kind before saving.";
    });
  }
  project.addEventListener("change", () => {
    for (const {name} of starterFields) form.elements.namedItem(name).value = "";
    reset();
  });
  reset();
  return {include, reset, async check(kind) {
    await defaultsReady;
    if (!kind || form.elements.kind.value !== kind) throw new Error("The available kinds changed. Check the ticket kind before saving.");
  }};
}
