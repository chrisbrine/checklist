import {button, el, note} from "./dom.js";

// The private desktop store supports compare-and-clear. Browser text stays in
// memory and is discarded with the grant snapshot, never written to localStorage.
const browser = new WeakMap();
const saves = new WeakMap();

function serialize(store, key, operation) {
  const queue = saves.get(store) ?? new Map();
  saves.set(store, queue);
  const name = JSON.stringify(key);
  const pending = (queue.get(name) ?? Promise.resolve()).then(operation);
  queue.set(name, pending);
  const finish = () => { if (queue.get(name) === pending) queue.delete(name); };
  pending.then(finish, finish);
  return pending;
}

function storeFor(app) {
  if (window.checklistDrafts) return window.checklistDrafts;
  const scope = app.state.projects;
  if (browser.has(scope)) return browser.get(scope);
  const entries = new Map();
  const store = {
    get: key => entries.get(String(key)),
    set: (key, text) => { entries.set(String(key), text); },
    clear(key, text) { if (entries.get(String(key)) === text) entries.delete(String(key)); },
  };
  browser.set(scope, store);
  return store;
}

function preview(form, draft) {
  const box = el("div");
  if (!draft) return note("No saved changes", "hint");
  box.append(note("Revision " + draft.revision, "hint"));
  for (const [key, text] of Object.entries(draft.fields)) {
    const label = form.elements.namedItem(key)?.closest("label")?.querySelector("span")?.textContent;
    box.append(el("strong", {text: label ?? key}), el("pre", {className: "owner-result", text}));
  }
  return box;
}

function compare(form, draft, resume, discard) {
  const box = el("section", {attrs: {role: "alert"}},
    note("This draft was written for revision " + draft.revision + ". Compare it with the current values below.", "warning"),
    preview(form, draft));
  box.append(button("Restore my changes", resume), button("Use current values", discard));
  form.prepend(box);
  return box;
}

function alternatives(form, record, choose) {
  const panel = el("section", {attrs: {role: "alert"}},
    note("Another window changed this draft. Choose a version before saving.", "warning"));
  const options = [record.text ?? "", ...new Set(Object.values(record.alternatives ?? {}))];
  for (const [index, text] of options.entries()) {
    const label = index ? "Keep this edit" : "Keep saved draft";
    panel.append(preview(form, text && JSON.parse(text)), button(label, () => choose(text, record)));
  }
  return panel;
}

function bindDraft(form, spec, store, key, revision) {
  const snapshot = () => Object.fromEntries(spec.fields.map(({name}) => [name, form.elements.namedItem(name).value]));
  const original = snapshot();
  const alert = note("", "warning");
  const panel = el("div");
  form.prepend(alert, panel);
  const controls = form.querySelector("fieldset"), submit = form.querySelector('[type="submit"]');
  let raw, version, conflict, resolving = false, unavailable = false;
  function enable(enabled) {
    controls.disabled = !enabled;
    submit.disabled = !enabled || Boolean(conflict);
  }
  function warn() {
    alert.textContent = "Draft storage is unavailable. Copy your edits before closing.";
  }
  function show(record) {
    conflict = record;
    panel.replaceChildren(alternatives(form, record, choose));
    submit.disabled = true;
  }
  function update(record) {
    version = record?.draftVersion;
    if (Object.keys(record?.alternatives ?? {}).length) show(record);
  }
  function restore(text) {
    raw = text;
    const draft = text && JSON.parse(text);
    function apply(fields) {
      for (const [name, value] of Object.entries({...original, ...fields})) {
        const field = form.elements.namedItem(name);
        if (field && typeof value === "string") field.value = value;
      }
      form.dispatchEvent(new Event("checklist:restored"));
      enable(true);
    }
    if (!draft || draft.revision === revision) return apply(draft?.fields);
    enable(false);
    const box = compare(form, draft, () => { box.remove(); apply(draft.fields); save(); },
      () => { box.remove(); queue(true); raw = ""; apply(); });
  }

  enable(false);
  let pending = serialize(store, key, async () => {
    const record = await (store.read ?? store.get)(key);
    update(record);
    if (conflict) return;
    const text = typeof record === "string" ? record : record?.text;
    if (text) restore(text);
    else enable(true);
  }).catch(() => {
    unavailable = true;
    warn();
    enable(true);
  });

  function queue(clear) {
    const text = raw;
    if (!text || unavailable) return;
    // Only successful local writes advance this editor's base. A conflicting
    // reply describes the winner, never the base for our next keystroke.
    pending = serialize(store, key, async () => {
      try {
        update(await (clear ? store.clear(key, text, version) : store.set(key, text, version)));
        alert.textContent = "";
      } catch (error) {
        if (error.conflict) show(error.conflict);
        else warn();
      }
    });
  }
  function save() {
    if (controls.disabled) return;
    const fields = Object.fromEntries(Object.entries(snapshot()).filter(([name, value]) => value !== original[name]));
    if (!Object.keys(fields).length) { queue(true); raw = ""; return; }
    raw = JSON.stringify({revision, fields});
    queue(false);
  }
  function choose(text, displayed) {
    if (resolving || conflict !== displayed) return;
    resolving = true;
    enable(false);
    pending = serialize(store, key, async () => {
      try {
        const result = await store.resolve(key, text, displayed);
        conflict = null;
        panel.replaceChildren();
        alert.textContent = "";
        update(result);
        if (!conflict) restore(text);
      } catch (error) {
        if (error.conflict) show(error.conflict);
        else warn();
      } finally { resolving = false; }
    });
  }
  form.addEventListener("input", save);
  form.addEventListener("change", save);
  return {
    async check() {
      await pending;
      if (conflict) throw new Error("Choose a draft before saving.");
    },
    async confirmed() { queue(true); await pending; },
  };
}

export function revisionDraft(spec, row, scope) {
  const key = [scope, JSON.stringify([row.project_id, row.id]), "1", "changes"];
  let draft;
  return {...spec,
    prepare(form, dialog, work) {
      spec.prepare?.(form, dialog, work);
      draft = bindDraft(form, spec, storeFor(work.app), key, String(row.revision));
    },
    async run(work, args, project) {
      if (!work.locked) await draft?.check();
      const receipt = await work.send(spec.method, project, args);
      await draft?.confirmed();
      return receipt;
    },
  };
}
