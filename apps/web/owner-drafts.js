import {noteAlias} from "./desktop-restored.js";
import {attachListeners} from "./dom.js";
import {settleField} from "./needs-you-fields.js";
/* The native store can retain only scoped text. Browser drafts stay in memory. */
import {conflict, conflictNotice} from "./draft-conflicts.js";

const drafts = () => globalThis.window?.checklistDrafts;
const pending = new Map();
const versions = new Map();
const bindings = new WeakMap();
const changed = "Another window changed this draft. Its saved version is protected. Compare the edits before sending.";

export function requestKey({project_id, id, revision}, field) {
  return [field === undefined ? "note:" + project_id : project_id, id, String(revision), field ?? "note"];
}

export const composerKey = key => ["composer", key, "1", "body"];

const problems = new Map();

export function draftStorageBusy() {
  return pending.size > 0 || problems.size > 0;
}

export function draftWarning(key) {
  if (!drafts()) return null;
  const name = JSON.stringify(key);
  const text = problems.get(name) ?? "";
  return conflictNotice(name, text);
}

function report(name, message) {
  if (message) problems.set(name, message);
  else problems.delete(name);
  for (const node of globalThis.document?.querySelectorAll?.("[data-draft-warning]") ?? []) {
    if (node.dataset.draftWarning !== name) continue;
    conflictNotice(name, message, node);
  }
}

function showConflict(key, snapshot) {
  const name = JSON.stringify(key);
  conflict(name, snapshot, text => {
    void enqueue(key, async () => {
      const result = await drafts().resolve(key, text, snapshot);
      for (const field of document.querySelectorAll("[data-draft-key]")) {
        if (field.dataset.draftKey !== name) continue;
        bindings.get(field)?.apply(text);
      }
      return result;
    }, "Could not resolve the conflict. Both versions are retained.");
  });
  report(name, changed);
}

function enqueue(key, update, failure) {
  const name = JSON.stringify(key);
  const prior = pending.get(name) ?? Promise.resolve();
  // A bridge read may have observed a revision that never reached this field.
  const next = prior.then(() => update(versions.get(name) ?? "0")).then(result => {
    if (result?.draftVersion) versions.set(name, result.draftVersion);
    if (result?.alternatives && Object.keys(result.alternatives).length) {
      showConflict(key, result);
    } else {
      conflict(name, null);
      report(name, "");
    }
    return result;
  }, error => {
    if (error?.conflict) showConflict(key, error.conflict);
    else report(name, failure);
  }).finally(() => {
    if (pending.get(name) === next) pending.delete(name);
  });
  pending.set(name, next);
  return next;
}

export function draftEvents(key, read, write, alias) {
  const store = drafts();
  // Passive redraws replace handlers on the same focused node. Preserve its
  // edit history, but invalidate reads started by an earlier binding.
  function bind(field) {
    const state = bindings.get(field) ?? {generation: 0, edits: 0};
    state.generation++;
    state.apply = text => {
      write(text, field);
      settleField(field);
    };
    bindings.set(field, state);
    return state;
  }
  async function focus({currentTarget}) {
    const state = bindings.get(currentTarget) ?? bind(currentTarget);
    if (!store || read() || currentTarget.readOnly || state.edits) return;
    const {generation, edits} = state;
    await enqueue(key, async () => {
      const record = await (store.read ?? store.get)(key, await alias?.());
      if (state.generation !== generation || state.edits !== edits || read() || !currentTarget.isConnected ||
          currentTarget.dataset.draftKey !== JSON.stringify(key)) return;
      const saved = typeof record === "string" ? record : record?.text;
      if (saved) state.apply(saved);
      return record;
    }, "Could not restore this draft. Try focusing the field again.");
  }
  focus.onBind = bind;
  return {
    focus,
    input({currentTarget}) {
      const state = bindings.get(currentTarget) ?? bind(currentTarget);
      state.edits++;
      const text = currentTarget.value;
      write(text, currentTarget);
      if (store) return enqueue(key, expected => store.set(key, text, expected),
        "Draft not saved on this device. Copy your text before leaving this page.");
    },
  };
}

function confirmed(key, text) {
  if (typeof text !== "string") return;
  const store = drafts();
  if (store) void enqueue(key, expected => store.clear(key, text, expected), "Sent, but the saved draft could not be cleared.");
  const detail = {key, revision: key[2]};
  globalThis.document?.dispatchEvent?.(new CustomEvent("checklist:draft-confirmed", {detail}));
}

// Capture before rendering the busy form. Retain these exact values on retry,
// separately from the trimmed, signed wire arguments.
export function draftSnapshot({method, args, projectId}, key, body) {
  if (method === "message_send" && /^(note|message):/.test(key)) {
    return [[composerKey(key), body?.trim() === args.body ? body : args.body]];
  }
  if (!["human_request_answer", "human_request_cancel"].includes(method)) return [];
  const row = {project_id: projectId, id: args.request_id, revision: args.expected_revision};
  const fields = [...(globalThis.document?.querySelectorAll?.("[data-draft-key]") ?? [])];
  const snapshot = (parts, text) => {
    const raw = fields.find(field => field.dataset.draftKey === JSON.stringify(parts))?.value;
    return [parts, raw?.trim() === text ? raw : text];
  };
  const entries = [];
  for (const answer of args.answers ?? []) {
    const id = answer.question_id ?? answer.field_id;
    if (id) entries.push(snapshot(requestKey(row, id), answer.text ?? answer.custom_text));
  }
  entries.push(snapshot(requestKey(row), args.explanation ?? args.reason));
  return entries;
}

export function confirmDrafts(intent, key) {
  for (const [parts, text] of intent.snapshot ?? draftSnapshot(intent, key)) confirmed(parts, text);
}

// The full owner dialog has a random action key. Persist only its note body,
// scoped to the selected project and destination, never other dialog fields.
export function bindNoteDraft(form, project, scope) {
  if (!drafts() || !scope) return null;
  const key = composerKey("note:" + JSON.stringify([project, ...scope]));
  const field = form.elements.namedItem("body");
  field.dataset.draftKey = JSON.stringify(key);
  field.after(draftWarning(key));
  const events = draftEvents(key, () => field.value, text => { field.value = text; }, () => noteAlias(scope));
  attachListeners(field, events);
  return () => {
    const raw = field.value;
    return () => confirmed(key, raw);
  };
}
