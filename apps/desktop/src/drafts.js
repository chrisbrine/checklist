// The form model supplies stable scope, request, revision and field identifiers.
// Only the form can distinguish a confirmed send from an edit made while sending.
async function captureParts(text, clear) {
  // Split by Unicode scalar, so neither IPC nor JSON can cut a surrogate pair.
  const chars = Array.from(text);
  for (let offset = 0, index = 0; offset < chars.length; offset += 2400, index++) {
    const last = offset + 2400 >= chars.length;
    const part = chars.slice(offset, offset + 2400).join("");
    await place("capture-part:" + JSON.stringify({index, text: part, last, clear}));
  }
}
const draft = (parts, text, clear = false, alias) => {
  if (!Array.isArray(parts) || parts.length !== 4 ||
      !parts.every(part => typeof part === "string" || Number.isSafeInteger(part)) ||
      (text !== null && typeof text !== "string")) throw new TypeError("Invalid draft");
  const key = JSON.stringify(parts);
  if (key === '["capture","floating","1","form"]' && text?.length > 2400) return captureParts(text, clear);
  return place("draft:" + JSON.stringify({key, text, clear, alias}));
};
Object.defineProperty(window, "checklistDrafts", {value: Object.freeze({
  get: async (key, alias) => (await draft(key, null, false, alias)).text ?? "",
  set: (key, text) => draft(key, text),
  clear: (key, confirmedText) => draft(key, confirmedText, true),
})});
