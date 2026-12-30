/* The native store can retain only scoped text. Browser drafts stay in memory. */
const drafts = () => globalThis.window?.checklistDrafts;
const pending = new Map();

export function requestKey({project_id, id, revision}, field) {
  return [field === undefined ? "note:" + project_id : project_id, id, String(revision), field ?? "note"];
}

export const composerKey = key => ["composer", key, "1", "body"];

function enqueue(key, update) {
  const name = JSON.stringify(key);
  const prior = pending.get(name) ?? Promise.resolve();
  const next = prior.then(update).catch(() => {}).finally(() => {
    if (pending.get(name) === next) pending.delete(name);
  });
  pending.set(name, next);
  return next;
}

export function draftEvents(key, read, write) {
  const store = drafts();
  let version = 0;
  return {
    async focus({currentTarget}) {
      if (!store || read() || currentTarget.readOnly) return;
      const before = version;
      const saved = await enqueue(key, () => store.get(key));
      if (!saved || version !== before || read() || !currentTarget.isConnected) return;
      if (currentTarget.dataset.draftKey === JSON.stringify(key)) write(saved);
    },
    input({currentTarget}) {
      version++;
      const text = currentTarget.value;
      write(text);
      if (store) void enqueue(key, () => store.set(key, text));
    },
  };
}

function confirmed(key, text) {
  if (typeof text !== "string") return;
  const store = drafts();
  if (store) void enqueue(key, () => store.clear(key, text));
  const detail = {key, revision: key[2]};
  globalThis.document?.dispatchEvent?.(new CustomEvent("checklist:draft-confirmed", {detail}));
}

export function confirmDrafts({method, args, projectId}, key) {
  if (method === "message_send" && /^(note|message):/.test(key)) return confirmed(composerKey(key), args.body);
  if (!["human_request_answer", "human_request_cancel"].includes(method)) return;
  const row = {project_id: projectId, id: args.request_id, revision: args.expected_revision};
  for (const answer of args.answers ?? []) {
    const id = answer.question_id ?? answer.field_id;
    if (id) confirmed(requestKey(row, id), answer.text ?? answer.custom_text);
  }
  confirmed(requestKey(row), args.explanation ?? args.reason);
}
