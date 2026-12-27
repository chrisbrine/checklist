/* Pure next-step sentence selector for a single ticket detail snapshot (docs/server/shared-tickets-design.md, "The next step").
 * Never joins two replies and never guesses an input absent from `step.known`. */

const dayFormat = new Intl.DateTimeFormat("en-GB", {day: "numeric", month: "long", timeZone: "UTC"});

function parseNonNegInt(value) {
  if (typeof value === "number" && Number.isInteger(value) && value >= 0) return value;
  if (typeof value !== "string" || !/^(0|[1-9]\d*)$/.test(value)) return null;
  const num = Number(value);
  return Number.isSafeInteger(num) ? num : null;
}

function formatDay(iso) {
  const ms = typeof iso === "string" && iso ? Date.parse(iso) : Number.NaN;
  return Number.isNaN(ms) ? null : dayFormat.format(new Date(ms));
}

function formatDuration(deltaMs) {
  const minutes = Math.max(1, Math.round(deltaMs / 60_000));
  if (minutes < 60) return `${minutes} minute${minutes === 1 ? "" : "s"}`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours} hour${hours === 1 ? "" : "s"}`;
  const days = Math.round(hours / 24);
  return `${days} day${days === 1 ? "" : "s"}`;
}

const stripControls = value => value.replace(/[\p{Bidi_Control}\0]/gu, "").trim();
const reasonString = reason => stripControls(typeof reason === "string" ? reason : typeof reason?.text === "string" ? reason.text : "");
const cleanName = value => (typeof value === "string" ? stripControls(value) || null : null);
const makeStep = (kind, sentence, button = null, action = null, extra = {}) => ({
  kind, sentence, button, action, target_id: extra.target_id ?? null, primary: Boolean(extra.primary), ...extra,
});

function archivedStep(step, known) {
  if (!known.has("closed_as")) return null;
  const day = known.has("ended_at") ? formatDay(step.ended_at) : null;
  const suffix = day ? ` on ${day}.` : ".";
  const text = {done: "Done, archived", canceled: "Canceled, archived"}[step.closed_as] ?? "Archived";
  return makeStep("archived", `${text}${suffix}`, "Unarchive…", "ticket_form:archive");
}

function closedStep(step, known, statusName, statusReason) {
  const day = known.has("ended_at") ? formatDay(step.ended_at) : null;
  const suffix = day ? ` on ${day}.` : ".";
  if (step.closed_as === "done") return makeStep("done", `Done${suffix}`, "Reopen…", "ticket_change:status");
  if (step.closed_as === "canceled") {
    const reason = reasonString(statusReason);
    return makeStep("canceled", reason ? `Canceled${suffix} ${reason}` : `Canceled${suffix}`, "Reopen…", "ticket_change:status");
  }
  const label = cleanName(statusName) || "Closed";
  return makeStep("closed_other", day ? `${label} on ${day}.` : label);
}

function quietHolderStep(holder, who, quietAt, nowMs) {
  const since = Date.parse(holder.last_sign_at ?? holder.quiet_after);
  const duration = formatDuration(nowMs - (Number.isNaN(since) ? quietAt : since));
  return makeStep("holder_quiet", `No sign of ${who} for ${duration}.`, "Check stopped work…", "work_form:check_stopped", {primary: true});
}

function holderStep(holder, nowMs) {
  if (holder.is_owner) return makeStep("holder_owner", "You are working on this.", "Submit evidence…", "work_form:submit", {primary: true});
  const quietAt = typeof holder.quiet_after === "string" ? Date.parse(holder.quiet_after) : Number.NaN;
  const who = cleanName(holder.name) ?? "an agent";
  if (!Number.isNaN(quietAt) && nowMs > quietAt) return quietHolderStep(holder, who, quietAt, nowMs);
  const extra = [holder.waiting ? `Waiting: ${cleanName(holder.waiting)}` : null, cleanName(holder.progress)].filter(Boolean);
  const sentence = extra.length ? `${who} works on this. ${extra.join(" · ")}` : `${who} works on this.`;
  return makeStep("holder_active", sentence, null, null, {refreshAt: quietAt >= nowMs ? quietAt : null});
}

function waitsForStep(step) {
  const target = step.waits_for;
  const key = cleanName(target.key) ?? "prerequisite";
  const title = cleanName(target.title);
  const clipped = title && title.length > 68 ? `${title.slice(0, 67)}…` : title;
  const count = parseNonNegInt(step.waits_count) ?? 1;
  const extra = count > 1 ? ` and ${count - 1} more` : "";
  const sentence = clipped ? `Waits for ${key} ${clipped}${extra}` : `Waits for ${key}${extra}`;
  return makeStep("waits_for", sentence, `Open ${key}`, "open_ticket", {primary: true, target_id: target.id ?? null, target});
}

const stop = value => ({done: true, value});
const next = {done: false, value: null};

function walkOwnerAndLife(step, known) {
  if (!known.has("owner_requests")) return stop(null);
  const requests = parseNonNegInt(step.owner_requests);
  if (requests === null) return stop(null);
  if (requests > 0) return stop(makeStep("owner_requests", "A question waits for you.", "Answer in Needs You", "open_request", {primary: true, target_id: step.first_request_id ?? null}));
  if (!known.has("life")) return stop(null);
  if (step.life === "trash") return stop(makeStep("trash", "This ticket is in Trash."));
  if (step.life === "archived") return stop(archivedStep(step, known));
  return next;
}

function walkCanonicalAndClosed(step, known, statusName, statusReason) {
  if (!known.has("canonical")) return stop(null);
  if (step.canonical) {
    const key = cleanName(step.canonical.key) ?? "canonical ticket";
    return stop(makeStep("canonical", `This is a duplicate of ${key}.`, `Open ${key}`, "open_ticket", {primary: true, target_id: step.canonical.id ?? null, target: step.canonical}));
  }
  if (!known.has("closed_as")) return stop(null);
  if (step.closed_as || step.life === "closed") return stop(closedStep(step, known, statusName, statusReason));
  return next;
}

function walkActiveWork(step, known, nowMs) {
  if (!known.has("readiness")) return stop(null);
  if (step.readiness === "draft") {
    if (!known.has("has_brief")) return stop(null);
    return stop(step.has_brief
      ? makeStep("draft_with_brief", "Not ready for pickup yet.", "Mark Ready", "ticket_change:status", {primary: true})
      : makeStep("draft_without_brief", "Write a brief before this can start.", "Edit…", "ticket_form:brief", {primary: true}));
  }
  if (!known.has("waits_for")) return stop(null);
  if (step.waits_for) return stop(waitsForStep(step));
  if (!known.has("holder")) return stop(null);
  if (step.holder) return stop(holderStep(step.holder, nowMs));
  return next;
}

function walkStartAndHold(step, known) {
  if (!known.has("owner_can_start")) return stop(null);
  if (step.owner_can_start === true) return stop(makeStep("owner_can_start", "Yours to start.", "Start my work", "work_form:start", {primary: true}));
  if (!known.has("release_hold")) return stop(null);
  if (step.release_hold) return stop(makeStep("release_hold", `Held for release set ${cleanName(step.release_hold)}.`));
  return next;
}

function walkGatesAndPickup(step, known, statusReason) {
  if (!known.has("gates")) return null;
  const openGates = step.gates ? parseNonNegInt(step.gates.open) : 0;
  if (openGates === null) return null;
  if (openGates > 0) return makeStep("gates_open", "Waits for a review.", "Prepare review…", "review_form:prepare");
  if (!known.has("can_complete")) return null;
  if (step.can_complete === true) return makeStep("can_complete", "Ready to complete.", "Check and complete…", "work_form:complete", {primary: true});
  if (!known.has("can_pick_up")) return null;
  if (step.can_pick_up === true) return makeStep("can_pick_up", "Ready for pickup.");
  const fallback = reasonString(statusReason);
  return fallback ? makeStep("reason", fallback) : null;
}

/** Pick the single next-step sentence and desktop action from one ticket detail `step` snapshot. */
export function selectNextStep(step, {statusName = "", statusReason = null, now = Date.now()} = {}) {
  if (!step || typeof step !== "object" || !Array.isArray(step.known)) return null;
  const known = new Set(step.known);
  const nowMs = typeof now === "string" ? Date.parse(now) : Number(now);
  const time = Number.isNaN(nowMs) ? Date.now() : nowMs;
  for (const stage of [
    () => walkOwnerAndLife(step, known),
    () => walkCanonicalAndClosed(step, known, statusName, statusReason),
    () => walkActiveWork(step, known, time),
    () => walkStartAndHold(step, known),
  ]) {
    const res = stage();
    if (res.done) return res.value;
  }
  return walkGatesAndPickup(step, known, statusReason);
}

/** Future epoch ms when a quiet-holder clock threshold flips `holder_working` to `holder_quiet`, or null. */
export function nextStepRefreshAt(step, now = Date.now()) {
  return selectNextStep(step, {now})?.refreshAt ?? null;
}
