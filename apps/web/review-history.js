import {el, note} from "./dom.js";
import {action} from "./owner-dialog.js";
import {collection, currentTicket, exactRevision} from "./work-context.js";
import {plainText, scrubWorkPayload} from "./conversations-view.js";

function line(title, value) {
  if (value == null || value === "") return null;
  const content = typeof value === "string" ? value : JSON.stringify(scrubWorkPayload(value), null, 2);
  return el("div", {}, el("b", {text: title}), el("pre", {className: "owner-result", text: plainText(content)}));
}

function findingCard(finding, resolutions) {
  const resolution = resolutions.find(r => r.finding_id === finding.id && r.id === finding.latest_resolution_id);
  return el("section", {className: "work-card"},
    el("h4", {text: [finding.severity, finding.state].join(" · ")}),
    line("Finding", finding.description), line(resolution?.disposition, resolution?.reason));
}

function submission(context, manifest) {
  if (!manifest) return note("The reviewed submission is unavailable.");
  const evidence = manifest.evidence;
  const attempt = collection(context, "attempts").find(row => row.id === manifest.attempt_id);
  return el("details", {}, el("summary", {text: "Reviewed submission · " + manifest.id}),
    line("Digest", manifest.digest), line("Report", attempt?.final_report),
    line("Decision", evidence?.decision?.text), line("Checks", evidence?.checks),
    line("Measures", evidence?.measures), line("Playtest", evidence?.playtest_bundle),
    line("Acceptance evidence", evidence?.acceptance_evidence));
}

function reviewCard(context, review) {
  const findings = collection(context, "findings").filter(row => row.first_review_id === review.id);
  const resolutions = collection(context, "finding_resolutions");
  const manifest = collection(context, "manifests").find(row => row.id === review.manifest_id);
  return el("article", {className: "work-card"},
    el("h3", {text: plainText(review.gate) + " · " + plainText(review.verdict)}),
    line("Rationale", review.reason), line("Report", review.final_report),
    line("Blocked on", review.blocked_on), line("Assessment", review.review_assessment),
    line("Checks", review.checks), ...findings.map(row => findingCard(row, resolutions)),
    submission(context, manifest));
}

export function historyStep(row, request) {
  return action("Review history", "task_context", [], undefined, {
    inspect: true, run: (work, _, project) => currentTicket(work, project, row, () => false),
    present(view, context) {
      const rows = collection(context, "reviews").filter(r => !request || r.review_request_id === request);
      const pending = collection(context, "review_requests").find(r => r.id === request);
      const manifest = collection(context, "manifests").find(m => m.id === pending?.manifest_id);
      if (rows.length) view.body.replaceChildren(...rows.map(r => reviewCard(context, r)));
      else view.body.replaceChildren(note(pending?.state ?? "No recorded verdicts."), ...(manifest ? [submission(context, manifest)] : []));
    },
  });
}

export function waiveStep(row, id) {
  const find = context => collection(context, "findings").find(f => f.id === id);
  return action("Check finding", "task_context", [], undefined, {inspect: true, async next(work, _, project) {
    const finding = find(await currentTicket(work, project, row, find));
    if (finding?.state !== "open") throw new Error("This finding is no longer open.");
    return action("Waive finding", "finding_waive", [{name: "reason", label: "Reason", type: "area", required: true}],
      input => ({...input, finding_id: id, expected_revision: exactRevision(finding.revision)}), {hint: finding.description});
  }});
}
