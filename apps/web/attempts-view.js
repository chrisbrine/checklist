/* Work health warnings, owner work actions, completion trigger and attempts list (CL-864 T7, rows 139-143, 154).
 * Evaluates quiet_after and wait_due_at against the page clock; silence never marks a holder stopped; never renders claim credentials. */
import {selectNextStep} from "./next-step.js";
import {button, disclosure, el, note} from "./dom.js";
import {formatWhen, plainText, providerLabel, scrubWorkPayload, workStateMark} from "./conversations-view.js";

function parseTimeMs(value) {
  if (!value) return null;
  const ms = Date.parse(value);
  return Number.isFinite(ms) ? ms : null;
}

/** Compute whether a holder has crossed `quiet_after` and whether a recorded wait passed `wait_due_at`. */
export function evaluateHealthClock(health, {now = Date.now(), holderName = null} = {}) {
  const nowMs = typeof now === "number" ? now : parseTimeMs(now) ?? Date.now();
  const quietMs = parseTimeMs(health?.quiet_after);
  const waitDueMs = parseTimeMs(health?.wait_due_at);
  const quiet = quietMs !== null && nowMs >= quietMs;
  const waitPast = waitDueMs !== null && nowMs >= waitDueMs;
  const who = plainText(holderName) || "an agent";
  const quietMinutes = quiet ? Math.max(1, Math.round((nowMs - quietMs) / 60_000)) : 0;
  return {
    quiet,
    quietNotice: quiet ? `No sign of ${who} past quiet threshold (${quietMinutes} min). Silence never frees a claim.` : null,
    waitPast,
    waitNotice: waitPast ? "Reported wait window has passed." : null,
  };
}

function warningNodes(clean, clock) {
  const items = [];
  if (clock.quietNotice) items.push(el("p", {className: "work-warning-line small change", text: clock.quietNotice}));
  if (clean.wait?.text) {
    const waitText = [plainText(clean.wait.text), clock.waitNotice].filter(Boolean).join(" · ");
    items.push(el("p", {className: "work-warning-line small", text: `Waiting: ${waitText}`}));
  } else if (clock.waitNotice) {
    items.push(el("p", {className: "work-warning-line small change", text: clock.waitNotice}));
  }
  for (const warning of clean.warnings ?? []) {
    const text = [plainText(warning.text), formatWhen(warning.at)].filter(Boolean).join(" · ");
    if (text) items.push(el("p", {className: "work-warning-line small change", text}));
  }
  if (clean.check_open) items.push(el("p", {className: "work-warning-line small quiet", text: "A liveness check is open."}));
  return items;
}

function healthStrip(health, {now, holderName, canCheckStopped, onWorkAction}) {
  const clean = scrubWorkPayload(health);
  if (!clean) return null;
  const clock = evaluateHealthClock(clean, {now, holderName});
  const items = warningNodes(clean, clock);
  if (!items.length && !clean.last_sign_at && !canCheckStopped) return null;
  const attention = Boolean(clean.warnings?.length) || clock.quiet;
  const sign = attention ? "change" : "accept";
  const checkBtn = canCheckStopped
    ? button("Check stopped work…", () => onWorkAction("check_stopped"), {className: "work-btn", data: {key: "work:check_stopped"}})
    : null;
  return el("div", {className: "work-health-banner", attrs: {role: "region", "aria-label": "Work health"}},
    el("div", {className: "work-row-head"},
      workStateMark(sign, sign, attention ? "Health attention" : "Work health"),
      clean.last_sign_at ? el("span", {className: "micro quiet", text: `Last sign ${formatWhen(clean.last_sign_at)}`}) : null,
      checkBtn),
    ...items);
}

function ownerActiveButtons(onWorkAction) {
  return [
    button("Save checkpoint…", () => onWorkAction("checkpoint"), {className: "work-btn", data: {key: "work:checkpoint"}}),
    button("Submit evidence…", () => onWorkAction("submit"), {className: "work-btn work-primary", data: {key: "work:submit"}}),
    button("Submit decision…", () => onWorkAction("decision"), {className: "work-btn", data: {key: "work:decision"}}),
    button("Release claim…", () => onWorkAction("release"), {className: "work-btn", data: {key: "work:release"}}),
    button("Recover claim…", () => onWorkAction("recover_claim"), {className: "work-btn work-quiet-btn", data: {key: "work:recover_claim"}}),
  ];
}

function completionAndStoppedButtons({detail, currentAttempt, isOwnerActive, onWorkAction}) {
  const btns = [];
  const step = detail.step ?? {};
  const closed = detail.summary.status_category === "done" || detail.summary.status_category === "canceled";
  if (detail.pending_rules || detail.summary.pending_policy_revision) {
    btns.push(button("Acknowledge review rules…", () => onWorkAction("acknowledge"), {className: "work-btn", data: {key: "work:acknowledge"}}));
  }
  if (!step.release_hold && !closed) {
    const isPrimary = Boolean(step.can_complete) && !isOwnerActive && !step.owner_can_start;
    btns.push(button("Check and complete…", () => onWorkAction("complete"), {
      className: isPrimary ? "work-btn work-primary" : "work-btn", data: {key: "work:complete"},
    }));
  }
  if (currentAttempt?.state === "active" && !isOwnerActive) {
    btns.push(button("Check stopped work…", () => onWorkAction("check_stopped"), {className: "work-btn", data: {key: "work:check_stopped:bar"}}));
  }
  return btns;
}

function ownerButtons({detail, currentAttempt, host, onWorkAction}) {
  if (!host?.can("work_form") || !detail?.summary) return null;
  const step = detail.step ?? {};
  const isOwnerActive = Boolean(step.holder?.is_owner) || (Boolean(currentAttempt?.is_owner) && currentAttempt?.state === "active");
  const btns = [];
  if (step.owner_can_start && (!host.owner || selectNextStep(step)?.kind === "owner_can_start")) {
    btns.push(button("Start my work", () => onWorkAction("start"), {className: "work-btn work-primary", data: {key: "work:start"}}));
  }
  if (isOwnerActive) btns.push(...ownerActiveButtons(onWorkAction));
  btns.push(...completionAndStoppedButtons({detail, currentAttempt, isOwnerActive, onWorkAction}));
  return btns.length ? el("div", {className: "work-actions-row"}, ...btns) : null;
}

function attemptTone(row) {
  const state = plainText(row.state).toLowerCase();
  if (state === "active") return ["active", "accept", "Active"];
  if (state === "completed" || state === "submitted") return ["accept", "wait", state[0].toUpperCase() + state.slice(1)];
  if (state === "released" || state === "abandoned" || state === "failed") return ["out", "out", state[0].toUpperCase() + state.slice(1)];
  return ["wait", "wait", state ? state[0].toUpperCase() + state.slice(1) : "Recorded"];
}

function currentAttemptCard(row) {
  const clean = scrubWorkPayload(row);
  const [sign, tone, label] = attemptTone(clean);
  const holder = clean.is_owner ? "You" : (plainText(clean.holder) || "an agent");
  const phase = plainText(clean.phase).replaceAll("_", " ") || "work";
  const meta = [
    clean.provider ? providerLabel(clean.provider) : null,
    clean.started_at ? `Started ${formatWhen(clean.started_at)}` : null,
    clean.last_checkpoint_at ? `Checkpoint ${formatWhen(clean.last_checkpoint_at)}` : null,
  ].filter(Boolean).join(" · ");
  return el("article", {className: "work-card work-attempt-current", attrs: {"aria-label": `Current attempt by ${holder}`}},
    el("div", {className: "work-row-head"},
      workStateMark(sign, tone, label),
      el("span", {className: "work-row-title", text: `${holder} · ${phase}`}),
      clean.outcome ? el("span", {className: "work-chip micro", text: plainText(clean.outcome)}) : null),
    meta ? el("p", {className: "micro quiet work-subline", text: meta}) : null,
    clean.waiting ? el("p", {className: "small change work-subline", text: `Waiting: ${plainText(clean.waiting)}`}) : null,
    clean.checkpoint ? el("p", {className: "small work-checkpoint", text: plainText(clean.checkpoint)}) : null);
}

function priorAttemptRow(row) {
  const clean = scrubWorkPayload(row);
  const holder = clean.is_owner ? "You" : (plainText(clean.holder) || "an agent");
  const phase = plainText(clean.phase).replaceAll("_", " ") || "work";
  const parts = [
    holder, phase, clean.provider ? providerLabel(clean.provider) : null,
    plainText(clean.outcome || clean.state), formatWhen(clean.ended_at || clean.started_at),
  ].filter(Boolean).join(" · ");
  return el("li", {className: "work-compact-row"},
    el("span", {className: "small", text: parts}),
    clean.checkpoint ? el("p", {className: "micro quiet work-subline", text: plainText(clean.checkpoint)}) : null);
}

function makeWorkActionHandler(summary, host, onAsk) {
  return form => {
    if (!summary) return;
    const payload = {project_id: summary.project_id, task_id: summary.id, revision: String(summary.revision), form};
    if (onAsk) return onAsk("work_form", payload);
    return void host?.ask("work_form", payload).catch(() => {});
  };
}

function earlierAttemptsDisclosure(earlier, expanded, onToggle) {
  if (!earlier.length) return null;
  return disclosure({
    label: `Earlier attempts (${earlier.length})`, key: "work:earlier-attempts", expanded: expanded.has("work:earlier-attempts"),
    onToggle: (k, next) => onToggle?.(k, next),
    content: () => [el("ul", {className: "work-compact-list"}, ...earlier.map(priorAttemptRow))],
  });
}

function splitAttempts(attempts) {
  const rows = (Array.isArray(attempts?.rows) ? attempts.rows : []).map(item => scrubWorkPayload(item));
  const current = rows.find(r => r.is_current || r.state === "active") ?? null;
  return {current, earlier: rows.filter(r => r !== current)};
}

function currentAttemptNode(current, earlier) {
  if (current) return currentAttemptCard(current);
  return earlier.length ? null : note("No work attempts recorded.", "small quiet");
}

/** Render work health top line, owner work/completion actions, and current + earlier attempts. */
export function renderAttemptsSection(opts = {}) {
  const {current, earlier} = splitAttempts(opts.attempts);
  const detail = opts.detail ?? null;
  const onWorkAction = makeWorkActionHandler(detail?.summary ?? null, opts.host, opts.onAsk);
  const holdText = detail?.step?.release_hold;
  const hold = holdText ? note(`Held for release set ${plainText(holdText)}.`, "small quiet") : null;
  const canCheckStopped = Boolean(opts.host?.can("work_form")) && current?.state === "active";
  const banner = healthStrip(opts.health, {
    now: opts.now ?? Date.now(), holderName: detail?.step?.holder?.name ?? current?.holder, canCheckStopped, onWorkAction,
  });
  const moreBtn = opts.attempts?.next ? button("Load more attempts", () => opts.onMore?.(), {className: "work-btn", data: {key: "work:more-attempts"}}) : null;
  return el("section", {className: "work-section", attrs: {"aria-label": "Work and attempts"}},
    banner, hold, ownerButtons({detail, currentAttempt: current, host: opts.host, onWorkAction}),
    el("div", {className: "work-section-head"}, el("h3", {text: "Attempts"})),
    currentAttemptNode(current, earlier), earlierAttemptsDisclosure(earlier, opts.expanded ?? new Set(), opts.onToggle), moreBtn);
}
