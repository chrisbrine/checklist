// The form model supplies stable scope, request, revision and field identifiers.
// Only the form can distinguish a confirmed send from an edit made while sending.
const draft = (parts, text, clear = false) => {
  if (!Array.isArray(parts) || parts.length !== 4 ||
      !parts.every(part => typeof part === "string" || Number.isSafeInteger(part)) ||
      (text !== null && typeof text !== "string")) throw new TypeError("Invalid draft");
  const key = JSON.stringify(parts);
  return place("draft:" + JSON.stringify({key, text, clear}));
};
Object.defineProperty(window, "checklistDrafts", {value: Object.freeze({
  get: async key => (await draft(key, null)).text ?? "",
  set: (key, text) => draft(key, text),
  clear: (key, confirmedText) => draft(key, confirmedText, true),
})});
