import {collection} from "./work-context.js";
import {coverage} from "./review-coverage.js";

// PostgreSQL history includes microseconds. Date alone can collapse two verdicts into one.
function instant(row) {
  const date = Date.parse(row.created_at);
  const fraction = row.created_at?.match(/\.(\d+)/)?.[1] ?? "";
  return date * 1000 + Number(fraction.padEnd(6, "0").slice(3, 6));
}

function findingChange(finding, resolutions, target, since) {
  const cutoff = target.verdict ? instant(target) : Infinity;
  const history = resolutions.filter(r => r.finding_id === finding.id && instant(r) <= cutoff)
    .sort((a, b) => instant(b) - instant(a));
  const latest = history[0];
  if (latest && instant(latest) <= since && ["resolved", "waived"].includes(latest.disposition)) return;
  if (latest && instant(latest) > since) {
    if (latest.disposition !== "waived" && latest.manifest_id !== target.manifest_id) {
      return {finding, state: "resolution target unavailable"};
    }
    const state = latest.waiver_kind ? "waived" : latest.disposition;
    return {finding, resolution: latest, state: state === "rejected" ? "open" : state};
  }
  return {finding, state: finding.first_review_id === target.id ? "new" : "open"};
}

function changes(context, target, history, previous) {
  const origins = new Map(history.map(r => [r.id, r.manifest_id]));
  const resolutions = collection(context, "finding_resolutions");
  const result = [];
  for (const f of collection(context, "findings")) {
    if (f.gate !== target.gate || !origins.has(f.first_review_id) || origins.get(f.first_review_id) !== f.manifest_id) continue;
    const change = findingChange(f, resolutions, target, previous ? instant(previous) : -Infinity);
    if (change) result.push(change);
  }
  return result;
}

function instructionMap(files) {
  if (!Array.isArray(files)) return;
  const paths = new Map();
  for (const file of files) {
    if (!file?.path || !file.sha256 || paths.has(file.path)) return;
    paths.set(file.path, file.sha256);
  }
  return paths;
}

function assessed(review) {
  const assessment = review.review_assessment;
  if (assessment?.target_manifest_id === review.manifest_id) return assessment.instruction_coverage;
}

function comparePaths(rows, label, first, second) {
  const left = instructionMap(first), right = instructionMap(second);
  if (!left || !right) {
    rows.push(label + " unavailable");
    return false;
  }
  let changed = false;
  for (const path of new Set([...left.keys(), ...right.keys()])) {
    if (left.get(path) === right.get(path)) continue;
    const action = !left.has(path) ? "added" : !right.has(path) ? "removed" : "changed";
    rows.push(label + " " + action + " · " + path);
    changed = true;
  }
  return changed;
}

function inputChanges(previous, target, before, after) {
  const rows = [];
  let scopeChanged = false;
  function compare(label, a, b, affectsScope = false) {
    if (a == null || b == null) rows.push(label + " unavailable");
    else if (a !== b) {
      rows.push(label + " changed");
      scopeChanged ||= affectsScope;
    }
  }
  compare("Acceptance", before.acceptance_revision, after.acceptance_revision, true);
  compare("Policy", before.policy_revision, after.policy_revision, true);
  compare("Requirements", previous.review_requirement_snapshot?.sha256, target.review_requirement_snapshot?.sha256, true);
  compare("Submission", before.digest, after.digest);
  const a = before.evidence, b = after.evidence;
  if (!a || !b) rows.push("Submission evidence unavailable");
  else {
    compare("Source", a.source_capture?.sha256, b.source_capture?.sha256);
    compare("Build", a.installed_build_id ?? "", b.installed_build_id ?? "", true);
    compare("Artifacts", JSON.stringify(a.artifact_refs ?? []), JSON.stringify(b.artifact_refs ?? []));
  }
  const instructions = comparePaths(rows, "Instruction", a?.source_capture?.instruction_refs, b?.source_capture?.instruction_refs);
  const coverage = comparePaths(rows, "Instruction coverage", assessed(previous), assessed(target));
  return {inputs: rows, scopeChanged: scopeChanged || instructions || coverage};
}

function ambiguous(reviews, target, cutoff, prior) {
  return reviews.some(r => !instant(r) || (r.id !== target.id && instant(r) === cutoff)) ||
    (prior.length > 1 && instant(prior[0]) === instant(prior[1]));
}

export function compareReview(context, target) {
  const reviews = collection(context, "reviews").filter(r => r.gate === target.gate);
  const manifests = collection(context, "manifests");
  const current = manifests.find(m => m.id === target.manifest_id);
  const cutoff = target.verdict ? instant(target) : Infinity;
  const prior = reviews.filter(r => instant(r) < cutoff).sort((a, b) => instant(b) - instant(a));
  const previous = prior[0];
  if (!target.gate || !current || !cutoff || ambiguous(reviews, target, cutoff, prior)) {
    return {error: "Comparison unavailable. The submission or review order is missing or ambiguous."};
  }
  const before = manifests.find(m => m.id === previous?.manifest_id);
  if (previous && !before) return {error: "Previous submission unavailable."};
  if (!target.verdict && previous && instant(previous) >= instant(target)) {
    return {error: "Stale request. Refresh the current review target."};
  }
  return describe(context, target, prior, previous, before, current);
}

function describe(context, target, prior, previous, before, current) {
  const history = target.verdict ? [target, ...prior] : prior;
  const findings = changes(context, target, history, previous);
  const olderPass = previous?.verdict !== "pass" && prior.find(r => r.verdict === "pass");
  const {inputs, scopeChanged} = previous ? inputChanges(previous, target, before, current) : {inputs: []};
  const stale = context.task.acceptance_revision != null && current.acceptance_revision !== context.task.acceptance_revision;
  return {previous, before, current, olderPass, findings, inputs, stale,
    ...coverage(before, current, previous, target, scopeChanged || stale)};
}
