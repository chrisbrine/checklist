/* CL-864 T4: honest note delivery state labels and paged delivery receipt disclosure (Rows 96, 106).
 * Reads `/v1/projects/{p}/messages/{m}/deliveries` with `no-store` (never sends ETag/If-None-Match). */
import {button, el, note} from "./dom.js";
import {ticketReads} from "./ticket-routes.js";

const bidiPattern = /[\u202A-\u202E\u2066-\u2069\u200E\u200F\u061C\0]/g;

/** Strip bidirectional control characters and NUL bytes from untrusted display text. */
export const plainText = value => (value == null ? "" : String(value).replace(bidiPattern, ""));

/** Format an ISO-8601 timestamp into local human text, or null when absent. */
export function formatStamp(value) {
  if (!value) return null;
  const parsed = new Date(value);
  return Number.isNaN(parsed.getTime()) ? plainText(value) : parsed.toLocaleString();
}

const stateLabels = Object.freeze({
  acknowledged: "Acknowledged",
  addressed: "Addressed",
  queued: "Queued",
  pending: "Pending",
  saved_for_pickup: "Saved for pickup",
  pickup_pending: "Saved for pickup",
  waived: "Waived",
  not_delivered_binding_stale: "Delivery unavailable",
});

/** Honest short delivery label. Never claims acknowledgment unless the server recorded it. */
export function deliveryStateWord(state) {
  if (!state) return null;
  if (Object.hasOwn(stateLabels, state)) return stateLabels[state];
  return plainText(state).replace(/_/g, " ");
}

/** Tone class pairing color with the delivery word. */
export function deliveryTone(state) {
  if (state === "acknowledged" || state === "addressed") return "accept";
  if (state === "queued" || state === "pending" || state === "saved_for_pickup" || state === "pickup_pending") return "wait";
  if (state === "not_delivered_binding_stale") return "change";
  return "quiet";
}

/** Fetch one page of note delivery receipts without ETag validators (`no-store`). */
export async function loadNoteDeliveries({reader, project, messageId, cursor = null, signal} = {}) {
  const path = ticketReads.noteDeliveries(project, messageId, cursor);
  const scope = {project_id: project, parent_id: messageId};
  const reply = await reader.json(path, "decodeNoteDeliveries", scope, signal);
  return reply?.data ?? reply;
}

function renderStep(step) {
  const who = step.actor ? ` · ${plainText(step.actor)}` : "";
  const at = formatStamp(step.at);
  return el("li", {className: "delivery-step micro quiet", text: `${plainText(step.text)}${who}${at ? ` · ${at}` : ""}`});
}

function deliveryTimingLine(row) {
  const parts = [
    row.queued_at ? `Queued ${formatStamp(row.queued_at)}` : null,
    row.acknowledged_at ? `Acknowledged ${formatStamp(row.acknowledged_at)}` : null,
    row.addressed_at ? `Addressed ${formatStamp(row.addressed_at)}` : null,
    row.waived_at ? `Waived ${formatStamp(row.waived_at)}` : null,
  ].filter(Boolean);
  return parts.length ? el("p", {className: "delivery-timing micro quiet", text: parts.join(" · ")}) : null;
}

function renderDeliveryRow(row) {
  // Without `agents_read`, `recipient` is null; show "an agent" without guessing a name or exposing IDs.
  const who = row.recipient ? plainText(row.recipient) : "an agent";
  const role = row.role ? plainText(row.role).replace(/_/g, " ") : null;
  const word = deliveryStateWord(row.state) ?? "Status unavailable";
  const steps = Array.isArray(row.steps) && row.steps.length
    ? el("ul", {className: "delivery-steps", attrs: {"aria-label": "Delivery steps"}}, ...row.steps.map(renderStep))
    : null;
  return el("li", {className: "delivery-row"},
    el("div", {className: "delivery-row-head"},
      el("span", {className: "delivery-recipient", text: who}),
      role ? el("span", {className: "micro quiet", text: role}) : null,
      el("span", {className: `delivery-state micro ${deliveryTone(row.state)}`, text: word})),
    deliveryTimingLine(row),
    steps);
}

function deliveryPanelBody({messageId, state, onMore, onRefresh}) {
  if (!state || (state.status === "loading" && !state.rows.length)) return [note("Loading delivery receipts…", "small quiet")];
  const nodes = [];
  if (state.error) nodes.push(note(plainText(state.error), "warning small"));
  if (state.rows.length) {
    nodes.push(el("ul", {className: "delivery-list", attrs: {"aria-label": "Delivery receipts"}}, ...state.rows.map(renderDeliveryRow)));
  } else if (!state.error) {
    nodes.push(note("Saved for pickup. No agent has picked up this note yet.", "small quiet"));
  }
  const controls = [];
  if (state.next && onMore) {
    controls.push(button(state.status === "loading" ? "Loading…" : "Load more receipts", () => onMore(messageId),
      {className: "link micro", data: {key: `delivery:more:${messageId}`}, attrs: {disabled: state.status === "loading"}}));
  }
  if (onRefresh) {
    controls.push(button("Refresh", () => onRefresh(messageId),
      {className: "link micro", data: {key: `delivery:refresh:${messageId}`}, attrs: {disabled: state.status === "loading"}}));
  }
  if (controls.length) nodes.push(el("div", {className: "delivery-controls"}, ...controls));
  return nodes;
}

/** Inline delivery state button and expandable receipt region for one note card. */
export function renderDeliveryDisclosure({messageId, deliveryState, expanded = false, receipts = null, onToggle, onMore, onRefresh}) {
  const word = deliveryStateWord(deliveryState);
  if (!word && !expanded) return {trigger: null, panel: null};
  const regionId = `note-deliveries-${messageId}`;
  const trigger = el("button", {
    className: `note-delivery-btn micro ${deliveryTone(deliveryState)}`,
    text: word ?? "Delivery",
    attrs: {type: "button", "aria-expanded": expanded ? "true" : "false", "aria-controls": regionId},
    data: {key: `delivery:toggle:${messageId}`},
    on: {click: () => onToggle?.(messageId, !expanded)},
  });
  const panel = expanded
    ? el("div", {className: "note-delivery-panel", attrs: {id: regionId, role: "region", "aria-label": "Delivery receipts"}},
      ...deliveryPanelBody({messageId, state: receipts, onMore, onRefresh}))
    : null;
  return {trigger, panel};
}

export const noteDeliveryModule = {ticket: "T4", ready: true};
