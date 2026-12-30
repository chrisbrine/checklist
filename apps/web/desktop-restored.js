// The Swift journal names note and request forms by digest. Resolve those
// names only with an exact live destination. Never guess a request revision.
import {hexDigest, textEncoder} from "./web-helpers.js";

async function digest(text) {
  return hexDigest(await crypto.subtle.digest("SHA-256", textEncoder.encode(text)));
}

export async function requestAlias(detail, field) {
  if (!detail?.form_identity || detail.target || detail.summary.review_request_id) return;
  const {id, form_revision} = detail.summary;
  if (!Number.isSafeInteger(Number(form_revision)) || Number(form_revision) <= 0) return;
  const identity = JSON.stringify([id, Number(form_revision), detail.form_identity, null, null, null, []]);
  const hash = await digest(identity.replaceAll("/", "\\/"));
  return ["request:" + hash, field ?? null];
}

export async function noteAlias([task, triage, correction, session]) {
  if (correction || session || Boolean(task) === Boolean(triage)) return;
  const prefix = task ? "strip-note:task:" : "detail-triage-note:";
  return [prefix + await digest(task || triage), "body"];
}

export function bindEditDraft(form, row) {
  const store = window.checklistDrafts;
  if (!store || !row.project_id || !row.id) return;
  const snapshot = [];
  for (const name of ["title", "brief"]) {
    const input = form.elements.namedItem(name);
    if (!input) continue;
    const key = ["ticket-edit", JSON.stringify([row.project_id, row.id]), String(row.revision), name];
    let edited = false;
    input.addEventListener("input", () => { edited = true; });
    void store.get(key).then(raw => {
      if (!raw || edited || !form.isConnected) return;
      const {original, value} = JSON.parse(raw);
      if (input.value !== original || typeof value !== "string") return;
      input.value = value;
      snapshot.push([key, raw]);
    }).catch(() => { form.querySelector('[role="alert"]').textContent = "Could not restore your edit."; });
  }
  return () => {
    const submitted = snapshot.slice();
    return () => submitted.forEach(([key, raw]) => void store.clear(key, raw));
  };
}
