// Browser-only state. App.wipe replaces the state object on sign-out.
// Never serialize a command, selected file or draft to browser storage.
const sessions = new WeakMap();
function session(state) {
  if (!sessions.has(state)) sessions.set(state, {drafts: new Map(), pending: new Map()});
  return sessions.get(state);
}

export function browserDrafts(state) { return session(state).drafts; }

export function pruneCaptures(state, available) {
  const active = sessions.get(state);
  if (!active) return;
  for (const [scope, record] of active.drafts) {
    if (!available(record.origin) || !available(record.project)) active.drafts.delete(scope);
  }
  for (const [method, entry] of active.pending) {
    if (entry.project ? available(entry.project) : state.projects.some(row => available(row.id))) {
      // A retained form may outlive other projects in its original picker.
      for (const option of entry.dialog.querySelectorAll("select[name=project] option")) {
        if (!available(option.value)) option.remove();
      }
      continue;
    }
    active.pending.delete(method);
    entry.work.close();
  }
}

export function clearCaptures(state) {
  pruneCaptures(state, () => false);
  sessions.delete(state);
}

const creates = new Set(["task_create", "epic_create", "project_create"]);

// Keep the actual disabled form, including the frozen input, file parts and
// OwnerWrites intent. Rebuilding it from editable fields would mint a new ID.
export function retainCreation(view, form, work, method) {
  const {app, dialog, close} = view;
  if (!creates.has(method) || window.checklistDrafts && method === "task_create") return false;
  const {pending} = session(app.state);
  const entry = {work, dialog};
  function held() { return pending.get(method) === entry; }
  work.keepRetry = (retry, focus) => {
    if (work.closed || !dialog.open) return;
    if (retry) {
      entry.project = form.elements.project?.value ?? view.project;
      entry.focus = focus;
      entry.inlineEpic = method === "task_create" && focus.type === "button";
      pending.set(method, entry);
      close.textContent = "Finish later";
    } else if (held()) {
      pending.delete(method);
      close.textContent = "Close";
    }
  };
  dialog.addEventListener("close", () => {
    if (!held() && !dialog.open) work.close();
  });
  return true;
}

export function resumeCreation(app, method) {
  if (!creates.has(method)) return false;
  const pending = sessions.get(app.state)?.pending;
  const ticket = pending?.get("task_create");
  const inlineEpic = method === "epic_create" && ticket?.inlineEpic;
  const entry = pending?.get(method) ?? (inlineEpic ? ticket : null);
  if (!entry) return false;
  const {dialog, focus} = entry;
  if (!dialog.open) {
    document.body.append(dialog);
    dialog.showModal();
  }
  focus.focus();
  return true;
}
