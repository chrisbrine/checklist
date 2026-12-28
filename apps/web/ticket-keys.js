import {button, el} from "./dom.js";

const editableTags = new Set(["INPUT", "TEXTAREA", "SELECT"]);
const isEditable = target => editableTags.has(target?.tagName?.toUpperCase?.() ?? "") || Boolean(target?.isContentEditable);

let helpDialog = null;

/** Open the keyboard shortcut reference dialog (`?`). */
export function openKeysHelp(modifier = "⌘") {
  if (!globalThis.document?.body) return;
  if (!helpDialog) {
    const entries = [
      ["↑ / ↓", "Previous or next ticket in visible order"], ["Return", "Open the focused ticket"],
      ["Space", "Preview files, or mark row in Select mode"], ["Escape", "Close popover, Select, details, or search"],
      ["/", "Focus ticket search"], ["F / V / S", "Open Filter, open View, toggle Select"],
      ["⇧F10", "Open row actions menu"], [`${modifier}R`, "Refresh without cache"],
    ];
    const list = el("dl", {className: "keys"}, ...entries.flatMap(([k, d]) => [el("dt", {}, el("kbd", {text: k})), el("dd", {text: d})]));
    helpDialog = el("dialog", {className: "keys-help", attrs: {"aria-label": "Keyboard shortcuts"}},
      el("h2", {text: "Keyboard shortcuts"}), list, button("Close", () => helpDialog.close(), {className: "primary"}));
    document.body.append(helpDialog);
  }
  if (typeof helpDialog.showModal === "function" && !helpDialog.open) helpDialog.showModal();
}

function handleEscape(ctx) {
  if (ctx.closePopovers()) return true;
  if (ctx.selection?.active) { ctx.onExitSelect(); return true; }
  if (ctx.hasDetail) { ctx.onCloseDetail(); return true; }
  if (ctx.hasSearch) { ctx.onClearSearch(); return true; }
  return false;
}

function handleListNav(event, ctx) {
  if ((event.key === "ArrowDown" || event.key === "ArrowUp") && ctx.inList) {
    event.preventDefault();
    ctx.onMove(event.key === "ArrowDown" ? 1 : -1);
    return true;
  }
  if (event.key === " " && ctx.inList && ctx.focusedTicket) {
    event.preventDefault();
    if (ctx.selection?.active) ctx.onToggleSelect(ctx.focusedTicket);
    else ctx.onPreview(ctx.focusedTicket);
    return true;
  }
  return false;
}

function handleSingleKey(event, ctx) {
  if (!ctx.singleKeyShortcuts) return false;
  const k = event.key.toLowerCase();
  if (k === "f") { event.preventDefault(); ctx.onOpenFilter(); return true; }
  if (k === "v") { event.preventDefault(); ctx.onOpenView(); return true; }
  if (k === "s" && ctx.canSelect) { event.preventDefault(); ctx.onToggleSelectMode(); return true; }
  if (event.key === "?") { event.preventDefault(); openKeysHelp(ctx.modifier); return true; }
  return false;
}

/** Shared ticket list keyboard handler (rows 23, 27, 45, 61, 63). Returns true when handled. */
export function handleTicketKeydown(event, ctx) {
  if (event.defaultPrevented || event.isComposing || event.metaKey || event.ctrlKey || event.altKey) return false;
  if (event.key === "Escape") return handleEscape(ctx);
  if (isEditable(event.target)) return false;
  if (handleListNav(event, ctx)) return true;
  if (event.key === "/" && ctx.singleKeyShortcuts) { event.preventDefault(); ctx.onFind(); return true; }
  return handleSingleKey(event, ctx);
}
