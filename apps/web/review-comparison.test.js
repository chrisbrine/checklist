import assert from "node:assert/strict";
import {test} from "node:test";
import {compareReview} from "./review-comparison.js";

const scope = {project_id: "p", task_id: "one"};
const when = n => "2026-12-31T12:00:00.00000" + n + "Z";
const check = (name, result = "passed", label) => ({name, result, label});
const proof = (item, name, ...refs) => ({item, evidence_refs: [{kind: "check", name}, ...refs]});
const fixture = sha256 => ({kind: "attachment", attachment_id: "fixture", sha256});
function manifest(id, checks, acceptance_evidence) {
  return {...scope, id, author_principal: "worker", digest: id.repeat(64), policy_revision: 3, acceptance_revision: 1,
    evidence: {checks, acceptance_evidence, source_capture: {sha256: id.repeat(64)}}};
}
function verdict(n, manifest_id, verdict, checks) {
  return {...scope, gate: "review", id: "v" + n, created_at: when(n), verdict, manifest_id, checks,
    review_requirement_snapshot: {sha256: "rule"}, review_assessment: {target_manifest_id: manifest_id,
      instruction_coverage: [{path: "nested/AGENTS.md", sha256: "stable"}]}};
}
function context() {
  const a = manifest("a", [check("A", "failed"), check("B"), check("C")],
    [proof(0, "A"), proof(1, "B", fixture("old")), proof(2, "C")]);
  const b = manifest("b", [check("A"), check("B")], [proof(0, "A"), proof(1, "B", fixture("new")),
    {item: 2, evidence_refs: [{kind: "carried", producer: a.author_principal, target: a.id, sha256: a.digest}]}]);
  const c = manifest("c", [check("D")], [proof(0, "D")]);
  const reviews = [verdict(2, "a", "reject", [...a.evidence.checks, check("D", "failed")]),
    verdict(5, "b", "reject", [check("A"), check("B"), check("D", "failed")]),
    verdict(8, "c", "pass", [check("D"), check("E"), check("F")])];
  return {project_id: "p", task: {id: "one", acceptance_revision: 1}, collections: {manifests: [a, b, c], reviews}};
}

test("CL-1057 replay preserves each round's findings and independent checks", () => {
  const ctx = context(), {reviews} = ctx.collections;
  ctx.collections.findings = reviews.slice(0, 2).flatMap((r, i) => Array.from({length: 2 - i}, (_, j) =>
    ({...scope, gate: r.gate, id: i + "-" + j, first_review_id: r.id, manifest_id: r.manifest_id, state: "resolved"})));
  ctx.collections.finding_resolutions = ctx.collections.findings.map((f, i) =>
    ({...scope, finding_id: f.id, disposition: "resolved", manifest_id: i < 2 ? "b" : "c", created_at: when(i < 2 ? 4 : 7)}));
  const deltas = reviews.map(r => compareReview(ctx, r));
  assert.deepEqual(deltas.map(d => d.findings.map(f => f.state)), [["new", "new"], ["resolved", "resolved", "new"], ["resolved"]]);
  assert.deepEqual(deltas.map(d => d.reviewed.filter(c => c.result === "passed").length), [2, 2, 3]);
  assert.deepEqual(deltas.map(d => d.reviewed.filter(c => c.result === "failed").length), [2, 1, 0]);
});

test("one failure and one changed fixture, one explicit carry, no change to the passed sibling", () => {
  const ctx = context(), {reviews} = ctx.collections;
  reviews[0].checks.pop();
  const sibling = {...verdict(3, "a", "pass", [check("foreign")]), task_id: "two"};
  reviews.push(sibling, {...sibling, task_id: "one", gate: "human_approval"}, {...sibling, task_id: "one", project_id: "other"});
  const original = structuredClone(ctx);
  const d = compareReview(ctx, reviews[1]);
  assert.equal(d.previous.id, "v2");
  assert.deepEqual(d.reruns, [{name: "A", reason: "failed", result: "passed"},
    {name: "B", reason: "attachment changed", result: "passed"}]);
  assert.deepEqual(d.carries.map(c => c.name), ["C"]);
  assert.match(d.carries[0].reason, /Verify applicability/);
  assert.deepEqual(ctx, original);
});

test("parameter changes, stale proof, changed nested instructions and unavailable originals", () => {
  const ctx = context(), {reviews, manifests} = ctx.collections;
  manifests[1].evidence.checks.push(check("C", "passed", "port 81"));
  const compare = () => compareReview(ctx, reviews[1]);
  assert.equal(compare().carries[0].reason, "parameters changed");
  reviews[1].review_assessment.instruction_coverage[0].sha256 = "edited";
  assert.ok(compare().inputs.includes("Instruction changed · nested/AGENTS.md"));
  assert.equal(compare().carries[0].reason, "scope changed");
  ctx.task.acceptance_revision++;
  assert.equal(compare().stale, true);
  manifests[0].digest = "different";
  assert.match(compare().carries[0].reason, /mismatched/);
  delete manifests[0].evidence;
  assert.ok(compare().inputs.includes("Submission evidence unavailable"));
  manifests.shift();
  assert.match(compare().error, /unavailable/);
});

test("open request keeps the intervening rejection distinct from an older pass and waiver", () => {
  const ctx = context(), {reviews} = ctx.collections;
  reviews[0].verdict = "pass";
  const target = reviews.pop();
  delete target.verdict;
  ctx.collections.findings = ["one", "two"].map(id => ({...scope, id, gate: "review", first_review_id: "v5", manifest_id: "b"}));
  ctx.collections.finding_resolutions = [{...scope, finding_id: "one", disposition: "waived", created_at: when(6)}];
  const d = compareReview(ctx, target);
  assert.equal(d.previous.verdict, "reject");
  assert.equal(d.olderPass.id, "v2");
  assert.deepEqual(d.findings.map(f => f.state), ["waived", "open"]);
  assert.deepEqual(d.carries, []);
  reviews[0].created_at = reviews[1].created_at;
  assert.match(compareReview(ctx, target).error, /ambiguous/);
});
