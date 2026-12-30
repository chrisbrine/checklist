// Tokens belong to this webview. Never adopt a newer revision on a rejected write.
const observed = new Map();
async function captureParts(text, clear, draftVersion) {
  const chars = Array.from(text);
  for (let offset = 0, index = 0; offset < chars.length; offset += 2400, index++) {
    const last = offset + 2400 >= chars.length;
    const part = chars.slice(offset, offset + 2400).join("");
    const reply = await place("capture-part:" + JSON.stringify({index, text: part, last, clear, draftVersion}));
    if (last) return reply;
  }
}
function draftKey(parts, text) {
  if (!Array.isArray(parts) || parts.length !== 4 ||
      !parts.every(part => typeof part === "string" || Number.isSafeInteger(part)) ||
      (text !== null && typeof text !== "string")) throw new TypeError("Invalid draft");
  return JSON.stringify(parts);
}
async function draft(parts, text, {clear = false, alias, expected, resolve} = {}) {
  const key = draftKey(parts, text);
  const draftVersion = expected ?? observed.get(key) ?? "0";
  const reply = key === '["capture","floating","1","form"]' && text?.length > 2400
    ? await captureParts(text, clear, draftVersion)
    : await place("draft:" + JSON.stringify({key, text, clear, alias, draftVersion, resolve}));
  if (reply.conflict) throw Object.assign(new Error("Another window changed this draft."), {conflict: reply});
  if (typeof reply.draftVersion !== "string") throw new Error("Missing draft version.");
  observed.set(key, reply.draftVersion);
  return reply;
}
Object.defineProperty(window, "checklistDrafts", {value: Object.freeze({
  get: async (key, alias) => (await draft(key, null, {alias})).text ?? "",
  read: (key, alias) => draft(key, null, {alias}),
  set: (key, text, expected) => draft(key, text, {expected}),
  clear: (key, confirmedText, expected) => draft(key, confirmedText, {clear: true, expected}),
  resolve: (key, text, snapshot) => draft(key, text, {expected: snapshot.draftVersion, resolve: snapshot.generation}),
})});

// A second native menu press can reach a floating form already on screen.
// Only an unspent capability issued to this window can read that snapshot.
if (typeof desktop !== "undefined" && desktop?.capabilities?.place === "capture") {
  window.checklistImportClipboard = async id => {
    const form = document.querySelector('dialog[open] form[data-owner="task_create"]');
    if (!form || form.querySelector("fieldset")?.disabled) return;
    const reply = await place("capture_clipboard:" + JSON.stringify({id}));
    if (reply.id !== id || !form.isConnected) return;
    const {title, brief} = form.elements;
    if (title.value || brief.value) brief.value += (brief.value ? "\n" : "") + reply.text;
    else {
      const [first, ...rest] = reply.text.split(/\r?\n/);
      title.value = first;
      brief.value = rest.join("\n");
    }
    brief.dispatchEvent(new Event("input", {bubbles: true}));
  };
}

window.checklistConnection = message => {
  document.querySelector("#desktop-connection")?.remove();
  if (!message) return;
  const banner = document.createElement("aside");
  banner.id = "desktop-connection";
  banner.className = "notice";
  banner.setAttribute("role", "alert");
  const reconnect = document.createElement("button");
  reconnect.textContent = "Reconnect";
  reconnect.onclick = () => place("reconnect");
  banner.append(message, " ", reconnect);
  document.body.prepend(banner);
};
