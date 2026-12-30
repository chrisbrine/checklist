// Restore explicit, identifiable text areas only. Never capture password or credential fields.
const draftKey = field => {
  if (!(field instanceof HTMLTextAreaElement) || field.autocomplete === "off") return null;
  const name = field.id || field.name || field.getAttribute("aria-label");
  if (!name || /password|secret|token|credential|private.key/i.test(name)) return null;
  return JSON.stringify([location.hash, name]);
};
const draft = (key, text) => place("draft:" + JSON.stringify({key, text}));
document.addEventListener("input", event => {
  const key = draftKey(event.target);
  if (key && event.isTrusted) void draft(key, event.target.value).catch(() => {});
}, true);
document.addEventListener("focusin", async event => {
  const field = event.target;
  const key = draftKey(field);
  if (!key || field.value) return;
  const saved = await draft(key, null).catch(() => null);
  if (!saved?.text || field.value || key !== draftKey(field)) return;
  field.value = saved.text;
  field.dispatchEvent(new Event("input", {bubbles: true}));
}, true);
