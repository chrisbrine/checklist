/* Shared state-machine primitives for desktop administration pages (intake, rounds, settings, storage). */
import {el} from "./dom.js";
import {utf8Bytes} from "./web-helpers.js";

export {utf8Bytes};
export const maxDraftBytes = 65536;

/** Order-insensitive deep equality over JSON-shaped objects and arrays (matches Swift dictionary ordering). */
export function deepEqual(left, right) {
  if (left === right) return true;
  if (!left || !right || typeof left !== "object" || typeof right !== "object") return false;
  if (Array.isArray(left) !== Array.isArray(right)) return false;
  const keys = Object.keys(left);
  return keys.length === Object.keys(right).length
    && keys.every(key => Object.hasOwn(right, key) && deepEqual(left[key], right[key]));
}

/** Verify a desktop admin bridge port matches its area and exposes required methods. */
export function isValidAdminPort(port, area, methods = ["read", "draft", "propose"]) {
  return port?.area === area && methods.every(method => typeof port[method] === "function");
}

/** Verify an admin snapshot carries the closed contract fields. */
export function isValidAdminSnapshot(snapshot) {
  return Boolean(snapshot?.version && snapshot.display && snapshot.drafts && Array.isArray(snapshot.proposals));
}

/** Resolve status banner text from snapshot message or per-area defaults. */
export const adminNotice = (snapshot, defaults) => snapshot?.message || defaults[snapshot?.status] || "";

/** Toggle aria-busy and inert on an admin container consistently. */
export function setAdminBusy(node, busy, {inert = true, removeWhenIdle = false} = {}) {
  if (inert) node.inert = busy;
  if (removeWhenIdle && !busy) node.removeAttribute("aria-busy");
  else node.setAttribute("aria-busy", String(busy));
}

/** Locate a descendant control with an exact `data-key` match. */
export function findByKey(container, key) {
  if (!key || !container?.querySelectorAll) return null;
  for (const node of container.querySelectorAll("[data-key]")) if (node.dataset.key === key) return node;
  return null;
}

/** Capture active focus key and text selection range inside `container` before inert/redraw. */
export function captureAdminFocus(container, {requireKey = false, extra = null} = {}) {
  const field = document.activeElement;
  if (!container?.contains?.(field)) return null;
  if (requireKey && !field.dataset?.key) return null;
  return {
    key: field.dataset?.key,
    start: field.selectionStart,
    end: field.selectionEnd,
    direction: field.selectionDirection,
    ...(extra ?? {}),
  };
}

/** Restore focus and caret selection by `data-key`, falling back to `aria-invalid` or heading. */
export function restoreAdminFocus(container, saved, {invalidFirst = false, allow = true, fallback = "h1"} = {}) {
  if (invalidFirst) {
    const invalid = container.querySelector('[aria-invalid="true"]');
    if (invalid) { invalid.focus(); return; }
  }
  if (!saved) return;
  const field = allow ? findByKey(container, saved.key) : null;
  if (!field) { container.querySelector(fallback)?.focus(); return; }
  field.focus({preventScroll: true});
  if (saved.start != null) field.setSelectionRange(saved.start, saved.end, saved.direction);
}

/** Validate that every string value fits its per-field UTF-8 byte limit and the combined JSON fits 64 KiB. */
export function draftWithinLimits(values, limits, maxTotal = maxDraftBytes) {
  const result = {};
  for (const [name, limit] of Object.entries(limits)) {
    if (typeof values[name] !== "string" || utf8Bytes(values[name]) > limit) return null;
    result[name] = values[name];
  }
  return utf8Bytes(JSON.stringify(result)) <= maxTotal ? result : null;
}

/** Read and bound-check all `[data-draft]` controls belonging to one draft group. */
export function readBoundedFormDraft(view, name, limits) {
  const values = {};
  for (const field of view.querySelectorAll("[data-draft]")) {
    if (field.dataset.draft !== name) continue;
    const key = field.dataset.field;
    const value = field.type === "checkbox" ? String(field.checked) : field.value;
    if (utf8Bytes(value) > limits[key]) {
      field.setCustomValidity("Shorten this value before continuing.");
      field.setAttribute("aria-invalid", "true");
      return null;
    }
    values[key] = value;
  }
  if (Object.keys(values).length !== Object.keys(limits).length || utf8Bytes(JSON.stringify(values)) > maxDraftBytes) return null;
  return values;
}

/** Readonly recovery textarea displaying unsaved text after a target/selection change. */
export function recoveryField(label, text, className = "field") {
  return el("label", {className}, label, el("textarea", {text, attrs: {readonly: true}}));
}
