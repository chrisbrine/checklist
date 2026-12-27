/* Review requirements summary (row 147), review gates, findings, waive/prepare/retry/release intents, and verdict history (rows 149-153).
 * Preserves rows 147 and 153 limitations: zero per-ticket requirement editors and zero independent verdict submission controls. */
import {button, disclosure, el, facts, note} from "./dom.js";
import {formatWhen, plainText, scrubWorkPayload, workStateMark} from "./conversations-view.js";

function requirementsSummary(requirements, {projectId, host, onAsk}) {
  const clean = scrubWorkPayload(requirements);
  const checks = Array.isArray(clean?.checks) ? clean.checks : [];
  const evidence = Array.isArray(clean?.required_evidence) ? clean.required_evidence : [];
  const openBtn = host?.can("native_sheet") && projectId
    ? button("Project Settings · Work…", () => {
      const payload = {project_id: projectId, sheet: "requirements"};
      if (onAsk) return onAsk("native_sheet", payload);
      return void host.ask("native_sheet", payload).catch(() => {});
    }, {className: "work-btn work-quiet-btn", data: {key: "work:requirements:settings"}})
    : null;
  return el("div", {className: "work-card work-requirements", attrs: {"aria-label": "Review requirements"}},
    el("div", {className: "work-row-head"}, el("h4", {text: "Review requirements"}), openBtn),
    el("p", {className: "micro quiet work-subline", text: "Set for the project and this kind of ticket."}),
    checks.length ? el("ul", {className: "work-req-checks"}, ...checks.map(text => el("li", {className: "small", text: plainText(text)}))) : null,
    clean?.reject_bar ? el("p", {className: "small work-subline", text: `Reject bar: ${plainText(clean.reject_bar)}`}) : null,
    evidence.length ? el("p", {className: "micro quiet work-subline", text: `Required evidence: ${evidence.map(plainText).join(", ")}`}) : null);
}

function groupReviewRows(rows) {
  const groups = new Map();
  for (const raw of rows) {
    const row = scrubWorkPayload(raw);
    const parent = row.kind === "finding" ? row.parent_gate : row;
    const key = parent?.id ? `${parent.project_id ?? ""}:${parent.id}` : `orphan:${row.id}`;
    const entry = groups.get(key) ?? {gate: null, parent: parent ?? null, findings: []};
    if (row.kind === "gate") entry.gate = row;
    else entry.findings.push(row);
    groups.set(key, entry);
  }
  return [...groups.values()];
}

function gateVisual(gate) {
  const verdict = plainText(gate?.verdict).toLowerCase();
  const state = plainText(gate?.state).toLowerCase();
  if (verdict === "pass" || verdict === "passed" || verdict === "accept") return ["accept", "accept", "Passed"];
  if (verdict === "reject" || verdict === "changes_requested") return ["change", "change", "Changes requested"];
  if (state === "active" || state === "queued") return ["look", "look", state === "active" ? "In review" : "Waiting for review"];
  if (state === "blocked" || state === "evidence_requested") return ["change", "change", state.replaceAll("_", " ")];
  return ["wait", "wait", state ? state[0].toUpperCase() + state.slice(1) : "Recorded"];
}

function waiveButton(finding, open, {projectId, taskId, host, onAsk}) {
  if (!open || !host?.can("review_form") || !projectId || !taskId) return null;
  return button("Waive…", () => {
    const payload = {project_id: projectId, task_id: taskId, form: "waive", finding_id: finding.id};
    if (onAsk) return onAsk("review_form", payload);
    return void host.ask("review_form", payload).catch(() => {});
  }, {className: "work-btn", data: {key: `work:waive:${finding.id}`}});
}

function findingRow(finding, ctx) {
  const severity = plainText(finding.severity) || "finding";
  const disp = plainText(finding.disposition || finding.state).toLowerCase() || "open";
  const open = disp === "open" || disp === "unresolved";
  return el("li", {className: "work-finding-row"},
    el("div", {className: "work-row-head"},
      workStateMark(open ? "change" : "accept", open ? "change" : "wait", `${severity} · ${disp}`),
      waiveButton(finding, open, ctx)),
    finding.text ? el("p", {className: "small work-subline", text: plainText(finding.text)}) : null,
    finding.resolution ? el("p", {className: "micro quiet work-subline", text: `Resolution: ${plainText(finding.resolution)}`}) : null,
    finding.waived_reason ? el("p", {className: "micro quiet work-subline", text: `Waived: ${plainText(finding.waived_reason)}`}) : null);
}

function nonHumanGateActions(gate, ctx, askReview) {
  const actions = [button("Inspect…", askReview("inspect"), {className: "work-btn work-quiet-btn", data: {key: `work:inspect-gate:${gate.id}`}})];
  const state = plainText(gate.state).toLowerCase();
  const isCurrent = gate.is_current !== false;
  const retryable = state === "blocked" || state === "evidence_requested" || plainText(gate.verdict).toLowerCase() === "reject";
  if (isCurrent && state === "queued") actions.push(button("Prepare…", askReview("prepare"), {className: "work-btn", data: {key: `work:prepare:${gate.id}`}}));
  if (isCurrent && retryable) actions.push(button("Retry…", askReview("retry"), {className: "work-btn", data: {key: `work:retry:${gate.id}`}}));
  if (ctx.ownerReviewClaim) actions.push(button("Release…", askReview("release"), {className: "work-btn", data: {key: `work:release-review:${gate.id}`}}));
  return actions;
}

function gateActions(gate, ctx) {
  if (!gate || !ctx.projectId || !ctx.taskId) return null;
  if (gate.gate === "human_approval") {
    if (!ctx.firstRequestId) return null;
    return el("div", {className: "work-actions-row"}, button("Answer in Needs You", () => {
      if (ctx.onOpenRequest) return ctx.onOpenRequest({id: ctx.firstRequestId, project_id: ctx.projectId});
      if (ctx.host?.can("open_request")) return void ctx.host.ask("open_request", {project_id: ctx.projectId, request_id: ctx.firstRequestId}).catch(() => {});
    }, {className: "work-btn", data: {key: `work:owner-verify:${gate.id}`}}));
  }
  if (!ctx.host?.can("review_form")) return null;
  const askReview = form => () => {
    const payload = {project_id: ctx.projectId, task_id: ctx.taskId, form, request_id: gate.id};
    if (ctx.onAsk) return ctx.onAsk("review_form", payload);
    return void ctx.host.ask("review_form", payload).catch(() => {});
  };
  return el("div", {className: "work-actions-row"}, ...nonHumanGateActions(gate, ctx, askReview));
}

function gateMetaLine(gateRow) {
  if (!gateRow) return null;
  const reviewer = plainText(gateRow.reviewer) || "an agent";
  return [gateRow.is_current === false ? "Earlier" : "Current", `Reviewer: ${reviewer}`, formatWhen(gateRow.decided_at)].filter(Boolean).join(" · ");
}

function gateVerifyDisclosure(gate, ctx) {
  if (!gate.manifest_id && !gate.sha256 && !gate.verdict_id) return null;
  const verifyKey = `work:gate-verify:${gate.id ?? "unknown"}`;
  return disclosure({
    label: "Verification info", key: verifyKey, expanded: ctx.expanded.has(verifyKey), onToggle: (k, next) => ctx.onToggle?.(k, next),
    content: () => [facts([["Submission", gate.manifest_id], ["Digest", gate.sha256], ["Verdict ID", gate.verdict_id], ["Revision", gate.revision]])],
  });
}

function gateCard(group, ctx) {
  const gate = group.gate ?? group.parent ?? {};
  const [sign, tone, statusWord] = gateVisual(gate);
  const meta = gateMetaLine(group.gate);
  const findingsNode = group.findings.length
    ? el("ul", {className: "work-findings-list", attrs: {"aria-label": "Findings"}}, ...group.findings.map(f => findingRow(f, ctx)))
    : null;
  return el("li", {className: "work-card work-gate-card"},
    el("div", {className: "work-row-head"},
      el("span", {className: "work-row-title", text: plainText(gate.gate || "Review").replaceAll("_", " ")}),
      workStateMark(sign, tone, statusWord)),
    meta ? el("p", {className: "micro quiet work-subline", text: meta}) : null,
    group.gate?.rationale ? el("p", {className: "small work-subline", text: plainText(group.gate.rationale)}) : null,
    group.gate?.report ? el("p", {className: "small quiet work-subline", text: plainText(group.gate.report)}) : null,
    gateActions(group.gate, ctx), findingsNode, gateVerifyDisclosure(gate, ctx));
}

function hasOwnerReviewClaim(detail, explicitFlag) {
  if (explicitFlag) return true;
  const holder = detail?.step?.holder;
  return Boolean(holder?.is_owner) && holder?.phase === "review";
}

function reviewContextOf(opts) {
  const detail = opts.detail ?? null;
  const summary = detail?.summary;
  return {
    projectId: summary?.project_id ?? null,
    taskId: summary?.id ?? null,
    host: opts.host ?? null,
    expanded: opts.expanded ?? new Set(),
    onToggle: opts.onToggle,
    onAsk: opts.onAsk,
    onOpenRequest: opts.onOpenRequest,
    ownerReviewClaim: hasOwnerReviewClaim(detail, opts.ownerReviewClaim),
    firstRequestId: detail?.step?.first_request_id ?? null,
  };
}

/** Render review requirements summary, review gates, findings, and read-only verdict history (rows 147, 149-153). */
export function renderReviewsSection(options = {}) {
  const {detail = null, review = null, onMore = null} = options;
  const ctx = reviewContextOf(options);
  const groups = groupReviewRows(Array.isArray(review?.rows) ? review.rows : []);
  const reqNode = detail?.requirements ? requirementsSummary(detail.requirements, ctx) : null;
  const listNode = groups.length ? el("ul", {className: "work-list"}, ...groups.map(group => gateCard(group, ctx))) : note("No review gates or verdicts recorded yet.", "small quiet");
  const moreBtn = review?.next ? button("Load more reviews", () => onMore?.(), {className: "work-btn", data: {key: "work:more-review"}}) : null;
  return el("section", {className: "work-section", attrs: {"aria-label": "Reviews"}},
    el("div", {className: "work-section-head"}, el("h3", {text: "Reviews"})),
    reqNode, listNode,
    el("p", {className: "micro quiet work-subline", text: "Independent verdicts are recorded by an eligible reviewer."}),
    moreBtn);
}
