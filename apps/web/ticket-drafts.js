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

function compare(form, draft, resume, discard) {
  const box = el("section", {attrs: {role: "alert"}},
    note("This draft was written for revision " + draft.revision + ". Compare it with the current values below.", "warning"));
  for (const [key, text] of Object.entries(draft.fields)) {
    const label = form.elements.namedItem(key)?.closest("label")?.querySelector("span")?.textContent;
    box.append(el("strong", {text: label ?? key}), el("pre", {className: "owner-result", text}));
  }
  box.append(button("Restore my changes", resume), button("Use current values", discard));
  form.prepend(box);
  return box;
}

export function revisionDraft(spec, row, scope) {
  const {prepare, method} = spec;
  const revision = String(row.revision);
  const key = [scope, JSON.stringify([row.project_id, row.id]), "1", "changes"];
  const snapshot = form => Object.fromEntries(spec.fields.map(({name}) => [name, form.elements.namedItem(name).value]));
  let confirmed;
  return {...spec,
    prepare(form, dialog, work) {
      prepare?.(form, dialog, work);
      const original = snapshot(form);
      const store = storeFor(work.app);
      const alert = note("", "warning");
      form.prepend(alert);
      const controls = form.querySelector("fieldset"), submit = form.querySelector('[type="submit"]');
      controls.disabled = submit.disabled = true;
      let raw, version, unavailable = false;
      const warn = () => { alert.textContent = "Draft storage changed or is unavailable. Copy your edits before closing."; };
      let pending = serialize(store, key, async () => {
        const record = await (store.read ?? store.get)(key);
        version = record?.draftVersion;
        raw = typeof record === "string" ? record : record?.text;
        restore(raw && JSON.parse(raw));
      }).catch(() => {
        unavailable = true;
        warn();
        controls.disabled = submit.disabled = false;
      });
      function queue(clear) {
        const text = raw;
        if (!text || unavailable) return;
        pending = serialize(store, key, async () => {
          if (unavailable) return;
          try {
            const result = await (clear ? store.clear(key, text, version) : store.set(key, text, version));
            version = result?.draftVersion;
          } catch {
            unavailable = true;
            warn();
          }
        });
      }
      function save() {
        if (controls.disabled) return;
        const fields = Object.fromEntries(Object.entries(snapshot(form)).filter(([name, value]) => value !== original[name]));
        if (!Object.keys(fields).length) { queue(true); raw = ""; return; }
        raw = JSON.stringify({revision, fields});
        queue(false);
      }
      function restore(draft) {
        const ready = () => { controls.disabled = submit.disabled = false; };
        if (!draft) return ready();
        function apply() {
          for (const [name, value] of Object.entries(draft.fields)) {
            const field = form.elements.namedItem(name);
            if (field && typeof value === "string") field.value = value;
          }
          form.dispatchEvent(new Event("checklist:restored"));
          ready();
        }
        if (draft.revision === revision) return apply();
        const box = compare(form, draft, () => { box.remove(); apply(); save(); },
          () => { box.remove(); queue(true); raw = ""; ready(); });
      }
      form.addEventListener("input", save);
      form.addEventListener("change", save);
      confirmed = async () => { queue(true); await pending; };
    },
    async run(work, args, project) {
      const receipt = await work.send(method, project, args);
      await confirmed?.();
      return receipt;
    },
  };
}
