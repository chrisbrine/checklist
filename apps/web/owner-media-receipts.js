/* A receipt read uses the original command address. A proxy error or an
 * unrelated receipt never settles a decision, even on a missing round. */
import {applicationFetch, host} from "./host.js";
import {Lane} from "./loader.js";
import {ownerQuery} from "./owner-actions.js";
import {check} from "./owner-media-snapshot.js";
import {AccessRequired, ReadRefused, readBoundedBytes, writeText} from "./read.js";

const problems = {
  MEDIA_ROUND_CLOSED: "This round is closed. Open a follow-up round to review more items.",
  MEDIA_MANIFEST_CHANGED: "The published items changed. Refresh and inspect the new set.",
  MEDIA_BASIS_CHANGED: "This item changed. Inspect the current version.",
  MEDIA_CONTEXT_ATTENTION: "The review instructions need attention. Review them before deciding.",
  MEDIA_CONTEXT_CHANGED: "The review instructions changed. Read them before deciding.",
  REVISION_CONFLICT: "This review changed. Inspect the current version.",
};
export const refusal = code => problems[code] ?? "Checklist refused this decision. Review the current item.";

async function body(response, signal) {
  if ([401, 403].includes(response.status)) throw new AccessRequired();
  check(response.headers.get("content-type")?.split(";")[0].trim().toLowerCase() === "application/json");
  const bytes = await readBoundedBytes(response, 2 * 1024 * 1024, signal);
  return JSON.parse(new TextDecoder("utf-8", {fatal: true}).decode(bytes));
}

function matches(result, sent) {
  const scope = {command_id: sent.commandId, project_id: sent.projectId, method: sent.method};
  for (const source of [result, result.reconciliation ?? {}]) {
    for (const [key, expected] of Object.entries(scope)) {
      if (Object.hasOwn(source, key) && source[key] !== expected) return false;
    }
  }
  return true;
}

function expired(status, result, sent) {
  const rec = result.reconciliation;
  return status === 410 && result.error?.code === "COMMAND_RESULT_EXPIRED" && matches(result, sent)
    && (rec?.outcome === "expired" || result.command_id === sent.commandId);
}

function noReceipt(status, result, rec) {
  return status === 404 && result.error?.code === "NOT_FOUND" && rec.outcome === "unavailable"
    && rec.stop_condition?.reason === "not_found" && !result.command_outcome;
}

function statusOf(status, result, sent, observation) {
  const rec = result.reconciliation;
  if (!matches(result, sent) || !rec || status >= 500) return "pending";
  if (expired(status, result, sent)) return "expired";
  // Checklist intentionally hides all identity fields on a missing command.
  if (noReceipt(status, result, rec)) return observation;
  if (rec.definitive !== true || result.command_id !== sent.commandId) return "pending";
  return terminal(status, result, rec);
}

function terminal(status, result, rec) {
  if (rec.outcome === "applied" && status === 200 && result.command_outcome === "succeeded") return "applied";
  if (rec.outcome === "failed" && ["failed", "rejected"].includes(result.command_outcome)) return "failed";
  return "pending";
}

function unchangedRound(round, args) {
  return round.revision === args.expected_revision && round.state === "open" && !round.context_attention
    && round.manifest?.id === args.manifest_id && round.manifest.digest === args.manifest_digest;
}

async function changedBasis(app, {projectId: project_id, args}) {
  const {round_id, items: [entry]} = args;
  const scope = {project_id, round_id};
  let round;
  try { round = await ownerQuery(app, "media_round_header", scope); }
  catch (error) {
    if (error instanceof ReadRefused && error.status === 404 && error.code === "NOT_FOUND") return "deleted";
    throw error;
  }
  check(round.project_id === project_id && round.id === round_id && Number.isSafeInteger(round.revision));
  check(typeof round.observed_context_token === "string" && round.observed_context_token);
  check(round.revision >= args.expected_revision);
  if (round.revision > args.expected_revision || round.observed_context_token !== args.observed_context_token) return "changed";
  check(unchangedRound(round, args));
  return changedItem(app, scope, entry);
}

async function changedItem(app, scope, entry) {
  const {round_id, project_id} = scope;
  const item = await ownerQuery(app, "media_item_get", {...scope, item_id: entry.item_id});
  check(item.id === entry.item_id && item.round_id === round_id && item.project_id === project_id && Number.isSafeInteger(item.revision));
  if (item.revision > entry.expected_revision) return "changed";
  check(item.revision === entry.expected_revision && item.target.id === entry.target_id);
  check(item.target.review_basis_signature === entry.review_basis_signature);
  return "unchanged";
}

export async function observeDecision(app, sent) {
  // Order is significant. An absence before the observed change is not proof.
  const observation = await changedBasis(app, sent).catch(() => "pending");
  const path = `/v1/commands/${encodeURIComponent(sent.commandId)}?project_id=${encodeURIComponent(sent.projectId)}`;
  return app.run(new Lane(), async signal => {
    const response = await host().fetch(path, {...applicationFetch, signal});
    const result = await body(response, signal);
    return {state: statusOf(response.status, result, sent, observation), code: result.error?.code};
  });
}

export async function issueDecision(app, sent) {
  const {projectId: project_id, commandId: command_id, method} = sent;
  return app.run(new Lane(), async signal => {
    const response = await host().write({method, projectId: project_id, commandId: command_id, args: sent.args, csrf: app.session.csrfToken, signal});
    if (!response.ok) {
      const result = await body(response, signal);
      const code = result.error?.code;
      if (expired(response.status, result, sent)) return {state: "expired"};
      if (!matches(result, sent) || !code || response.status >= 500 || result.command_outcome === "unknown") return {state: "pending"};
      if (result.command_outcome === "rejected" || Object.hasOwn(problems, code) || code === "INVALID_INPUT") {
        return {state: "failed", code};
      }
      return {state: "pending"};
    }
    const text = await writeText(response, method, signal);
    const receipt = host().decodeReceipt(app.core, text, {project_id, command_id, method});
    return receipt.status === "succeeded" ? {state: "applied", receipt} : {state: "pending"};
  });
}
