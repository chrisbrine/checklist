/* Attached ticket conversations, provider handoffs (Codex, Claude, Gemini) and shared work sanitizers (CL-864 T7, rows 144-146).
 * Preserves hidden Start/Open in T3, requires host-proved closure before calling a conversation stopped, and strips all secrets/bidi. */
import {button, el, note} from "./dom.js";
import {glyph} from "./glyphs.js";

/** Credential and transport fields that must never be rendered, accepted into state, or logged. */
export const secretFieldNames = Object.freeze(new Set([
  "claim_token", "attempt_token", "session_token", "direction_cursor", "destination_token",
  "authorization_secret", "authorization_token", "owner_signature", "signature",
  "lease_id", "hold_id", "membership_snapshot", "object_key", "proof_id",
  "host_path", "workspace_path", "working_directory", "local_path",
]));

const providerTitles = Object.freeze({codex: "Codex", claude: "Claude", gemini: "Gemini"});
const closedStates = new Set(["ended", "closed"]);
const provedObservations = new Set(["confirmed_closed", "closed_proved"]);
const bidiPattern = /[\u061C\u200E\u200F\u202A-\u202E\u2066-\u2069\0]/g;

/** Remove Unicode bidi override/isolate controls and NULs from untrusted display strings. */
export function plainText(value) {
  if (value === null || value === undefined) return "";
  return String(value).replace(bidiPattern, "");
}

/** Format an RFC 3339 timestamp for display without guessing missing dates. */
export function formatWhen(value) {
  if (!value) return null;
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? plainText(value) : date.toLocaleString();
}

/** Return the human display name for a supported provider (Codex, Claude, Gemini). */
export function providerLabel(provider) {
  const raw = plainText(provider).trim().toLowerCase();
  if (Object.hasOwn(providerTitles, raw)) return providerTitles[raw];
  return raw ? raw[0].toUpperCase() + raw.slice(1) : "Unknown provider";
}

/** Recursively drop forbidden secret/credential keys from any object or array before UI rendering or logging. */
export function scrubWorkPayload(value, depth = 0) {
  if (depth > 16 || value === null || value === undefined || typeof value !== "object") return value;
  if (Array.isArray(value)) return value.map(item => scrubWorkPayload(item, depth + 1));
  const clean = {};
  for (const [key, entry] of Object.entries(value)) {
    if (secretFieldNames.has(key.toLowerCase())) continue;
    clean[key] = scrubWorkPayload(entry, depth + 1);
  }
  return clean;
}

/** Build a safe state indicator pairing a shape glyph, color token and accessible word. */
export function workStateMark(sign, tone, word) {
  return el("span", {className: `state ${tone}`}, glyph(sign), el("span", {text: plainText(word)}));
}

function closedConversationState(observation) {
  if (provedObservations.has(observation)) {
    return {sign: "out", tone: "out", status: "Closed (proved)", detail: "Host proved native process and registry are gone."};
  }
  return {sign: "stale", tone: "stale", status: "Closure unproved", detail: "Independent host proof of process and registry absence is required."};
}

function idleConversationState(lifecycle, observation) {
  const status = lifecycle ? lifecycle[0].toUpperCase() + lifecycle.slice(1) : "Idle";
  const hasObs = Boolean(observation) && observation !== "unknown";
  const detail = hasObs ? `Observation: ${observation.replaceAll("_", " ")}` : "Observation unknown";
  return {sign: "wait", tone: "wait", status, detail};
}

/** Determine honest conversation lifecycle presentation. Silence or unverified exit never claims a conversation stopped. */
export function describeConversation(conv) {
  const lifecycle = plainText(conv?.lifecycle).toLowerCase();
  const observation = plainText(conv?.observation).toLowerCase();
  if (closedStates.has(lifecycle)) return closedConversationState(observation);
  if (lifecycle === "active" || lifecycle === "connected") {
    return {sign: "active", tone: "accept", status: "Active", detail: observation === "observed" ? "Observed active" : "Observation unknown"};
  }
  if (lifecycle === "quiet") {
    return {sign: "stale", tone: "stale", status: "Quiet", detail: "Silence never proves closure or frees a claim."};
  }
  return idleConversationState(lifecycle, observation);
}

function conversationRow(conv) {
  const name = plainText(conv.label) || "an agent";
  const provider = providerLabel(conv.provider);
  const role = plainText(conv.role).replaceAll("_", " ");
  const state = describeConversation(conv);
  return el("li", {className: "work-card work-conv-row"},
    el("div", {className: "work-row-head"},
      el("span", {className: "work-row-title", text: name}),
      el("span", {className: "work-chip micro", text: provider}),
      role ? el("span", {className: "micro quiet", text: role}) : null,
      workStateMark(state.sign, state.tone, state.status)),
    el("p", {className: "small quiet work-subline", text: state.detail}));
}

function dispatchIntent(host, onAsk, kind, payload) {
  if (onAsk) return onAsk(kind, payload);
  return void host.ask(kind, payload).catch(() => {});
}

function handoffActions({projectId, taskId, host, canCodexDraft, onAsk}) {
  if (!host?.available) return null;
  const ask = (kind, payload) => () => dispatchIntent(host, onAsk, kind, payload);
  const actions = [];
  if (host.can("handoff_form")) {
    actions.push(button("Continue…", ask("handoff_form", {project_id: projectId, task_id: taskId, form: "manual"}),
      {className: "work-btn", data: {key: "work:handoff:manual"}}));
    if (host.owner?.active) {
      actions.push(button("Delivery readiness…", ask("work_form", {project_id: projectId, task_id: taskId, form: "readiness"}),
        {className: "work-btn", data: {key: "work:handoff:readiness"}}));
    }
    if (canCodexDraft || host.owner?.active) {
      actions.push(button("Codex draft…", ask("handoff_form", {project_id: projectId, task_id: taskId, form: "codex"}),
        {className: "work-btn", data: {key: "work:handoff:codex"}}));
    }
    actions.push(button("Access…", ask("handoff_form", {project_id: projectId, task_id: taskId, form: "access"}),
      {className: "work-btn", data: {key: "work:handoff:access"}}));
  }
  if (host.can("native_sheet")) {
    actions.push(button("Provider settings…", ask("native_sheet", {project_id: projectId, sheet: "project_settings"}),
      {className: "work-btn work-quiet-btn", data: {key: "work:handoff:settings"}}));
  }
  return actions.length ? el("div", {className: "work-actions-row"}, ...actions) : null;
}

/** Render attached conversations and native provider handoffs (Codex, Claude, Gemini). Start/Open in T3 stay hidden. */
export function renderConversationsSection({projectId, taskId, conversations = [], host = null, canCodexDraft = false, onAsk = null} = {}) {
  const clean = Array.isArray(conversations) ? conversations.map(item => scrubWorkPayload(item)) : [];
  const actions = projectId && taskId ? handoffActions({projectId, taskId, host, canCodexDraft, onAsk}) : null;
  const body = clean.length
    ? el("ul", {className: "work-list", attrs: {"aria-label": "Attached conversations"}}, ...clean.map(conversationRow))
    : note("No attached conversations recorded.", "small quiet");
  const guidance = host?.can("handoff_form")
    ? el("p", {className: "micro quiet work-subline", text: "Continue prepares Codex, Claude, or Gemini instructions without starting a session or claim."})
    : null;
  return el("section", {className: "work-section", attrs: {"aria-label": "Conversations"}},
    el("div", {className: "work-section-head"}, el("h3", {text: "Conversations"})),
    actions, body, guidance);
}
