import {noteAlias} from "./desktop-restored.js";
import {attachListeners} from "./dom.js";
import {settleField} from "./needs-you-fields.js";
/* The native store can retain only scoped text. Browser drafts stay in memory. */
import {conflict, conflictNotice} from "./draft-conflicts.js";

const drafts = () => globalThis.window?.checklistDrafts;
const pending = new Map();
const superseded = Symbol("superseded");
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

function historyFor(name) {
  if (!versions.has(name)) versions.set(name, {base: "0", edits: 0});
  return versions.get(name);
}

function controls(name) {
  return [...document.querySelectorAll("[data-draft-key]")].filter(field => field.dataset.draftKey === name);
}

function showConflict(key, snapshot) {
  const name = JSON.stringify(key);
  conflict(name, snapshot, text => {
    const history = historyFor(name);
    const {edits, base} = history;
    const local = controls(name)[0]?.value;
    void enqueue(key, async () => {
      const result = await drafts().resolve(key, text, snapshot);
      if (history.edits !== edits) {
        // The accepted choice cleared the alternatives. A stale empty save
        // cannot recreate one, so retain the displaced text before Backspace.
        const other = local === text ? snapshot.text : local;
        if (history.erased && other && other !== text) await drafts().set(key, other, await base);
        return superseded;
      }
      history.base = result.draftVersion;
      for (const field of controls(name)) bindings.get(field)?.apply(text);
      return result;
    }, "Could not resolve the conflict. Both versions are retained.");
  });
  report(name, changed);
}

// Capture the revision at the event, including only preceding local writes.
// A later focus read or choice cannot change the base of a queued keystroke.
function save(key, text, store, clear = false) {
  const history = historyFor(JSON.stringify(key));
  const {base} = history;
  // A send receipt can arrive after Backspace. It has a place in the write
  // queue, but it says nothing about the text now visible in this field.
  if (!clear) {
    history.edits++;
    history.erased = !text;
  }
  const next = enqueue(key, async () => clear ? store.clear(key, text, await base) : store.set(key, text, await base),
    clear ? "Sent, but the saved draft could not be cleared." : "Draft not saved on this device. Copy your text before leaving this page.");
  history.base = next.then(result => result?.draftVersion ?? base);
  return next;
}

function enqueue(key, update, failure) {
  const name = JSON.stringify(key);
  const prior = pending.get(name) ?? Promise.resolve();
  const next = prior.then(() => update()).then(result => {
    if (result === superseded) return;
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

export function draftEvents(key, read, write, alias, restore = write) {
  const store = drafts();
  // Passive redraws replace handlers on the same focused node. Preserve its
  // edit history, but invalidate reads started by an earlier binding.
  function bind(field) {
    const state = bindings.get(field) ?? {generation: 0, edits: 0};
    state.generation++;
    state.apply = (text, version) => {
      restore(text, field, version);
      settleField(field);
    };
    bindings.set(field, state);
    return state;
  }
  async function focus({currentTarget}) {
    const state = bindings.get(currentTarget) ?? bind(currentTarget);
    if (!store || read() || currentTarget.readOnly || state.edits) return;
    const {generation, edits} = state;
    const history = historyFor(JSON.stringify(key));
    const {base} = history;
    await enqueue(key, async () => {
      const record = await (store.read ?? store.get)(key, await alias?.());
      if (history.base !== base || state.generation !== generation || state.edits !== edits || read() || !currentTarget.isConnected ||
          currentTarget.dataset.draftKey !== JSON.stringify(key)) return superseded;
      const saved = typeof record === "string" ? record : record?.text;
      if (record?.draftVersion) history.base = record.draftVersion;
      if (saved) state.apply(saved, record?.draftVersion);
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
      const saving = store && save(key, text, store);
      write(text, currentTarget, saving);
      return saving;
    },
  };
}

function confirmed(key, text) {
  if (typeof text !== "string") return;
  const store = drafts();
  if (store) void save(key, text, store, true);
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

// Keep delivery choices in the current workspace. The native store owns text
// across windows, so a matching body alone cannot identify its audience.
function restoreNote(form, draft) {
  const {audience, session, requires_action: direction} = form.elements;
  if (audience) {
    const value = draft?.audience ?? "choose";
    if (![...audience.options].some(option => option.value === value)) {
      const choice = new Option(value === "choose" ? "Choose a recipient…" : "Checking recipient…", value);
      choice.disabled = value === "choose";
      audience.add(choice);
    }
    audience.value = value;
  }
  if (session) session.value = draft?.session ?? "";
  if (direction) direction.checked = Boolean(draft?.direction);
  form.dispatchEvent(new Event("checklist:note-restored"));
}

export function bindNoteDraft(form, project, scope, writes) {
  if (!scope) return null;
  const destination = JSON.stringify([project, ...scope]);
  const state = writes.form("dialog-note:" + destination);
  state.noteProject = project;
  const {body, audience, session, requires_action: direction} = form.elements;
  const key = composerKey("note:" + destination);
  const native = drafts();
  let stamp, verifySession = false;

  function remember() {
    state.draft = body.value ? {body: body.value, stamp, audience: audience?.value,
      session: session?.value, direction: direction?.checked, verifySession} : {};
  }
  if (native) {
    body.dataset.draftKey = JSON.stringify(key);
    body.after(draftWarning(key));
    const events = draftEvents(key, () => body.value, (text, field, saving) => {
      const edit = stamp = {};
      void saving.then(reply => { edit.version = reply?.draftVersion; });
    }, () => noteAlias(scope), (text, field, version) => {
      const known = version && state.draft.stamp?.version === version && state.draft.body === text;
      stamp = {version};
      field.value = text;
      verifySession = known ? state.draft.verifySession : Boolean(session && !audience);
      restoreNote(form, known ? state.draft : null);
      remember();
    });
    attachListeners(body, events);
  } else if (state.draft.body) {
    body.value = state.draft.body;
    restoreNote(form, state.draft);
  }
  form.addEventListener("input", remember);
  form.addEventListener("change", remember);
  return () => {
    if (audience && (audience.value === "choose" || audience.selectedIndex < 0)) {
      audience.focus();
      throw new Error("Choose a recipient for this restored note.");
    }
    if (verifySession && !session.value.trim() && !window.confirm("The saved recipient is unknown. Send to all participants?")) {
      throw new Error("Check the recipient before sending.");
    }
    remember();
    const submitted = state.draft;
    return () => {
      if (state.draft === submitted) state.draft = {};
      if (native) confirmed(key, submitted.body);
    };
  };
}
