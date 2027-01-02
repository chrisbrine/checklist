import {el, note} from "./dom.js";
import {compareReview} from "./review-comparison.js";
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
    el("h4", {text: plainText(["Latest status", finding.severity, finding.state].join(" · "))}),
    line("Finding", finding.description), line(resolution?.disposition, resolution?.reason));
}

function submission(context, manifest, label = "Reviewed submission") {
  if (!manifest) return note("The reviewed submission is unavailable.");
  const evidence = manifest.evidence;
  const attempt = collection(context, "attempts").find(row => row.id === manifest.attempt_id);
  return el("details", {}, el("summary", {text: label + " · " + manifest.id}),
    line("Digest", manifest.digest), line("Producer", manifest.author_principal),
    line("Source", evidence?.source_capture), line("Artifacts", evidence?.artifact_refs), line("Build", evidence?.installed_build_id),
    line("Acceptance revision", manifest.acceptance_revision), line("Policy revision", manifest.policy_revision), line("Report", attempt?.final_report),
    line("Decision", evidence?.decision?.text), line("Checks", evidence?.checks),
    line("Measures", evidence?.measures), line("Playtest", evidence?.playtest_bundle),
    line("Acceptance evidence", evidence?.acceptance_evidence));
}

function bullet(value) {
  return el("li", {text: plainText(value)});
}

function checkList(title, checks) {
  if (!checks.length) return note(title + " unavailable.");
  return el("section", {}, el("b", {text: title}), el("ul", {}, ...checks.map(c =>
    bullet([c.name, c.label, c.result || "result unavailable"].filter(Boolean).join(" · ")))));
}

function changeRow({state, finding, resolution}) {
  return el("details", {}, el("summary", {text: plainText([state, finding.severity, finding.description].join(" · "))}),
    line("Finding", finding.id), line("Opened on", finding.manifest_id), line("Original proof", finding.evidence_refs),
    line("Disposition", resolution?.disposition), line("Reason", resolution?.reason),
    line("Decided on", resolution?.manifest_id), line("Resolution proof", resolution?.evidence_refs));
}

function recheck(row) {
  const result = (label, prior, current) => label + " · " + (prior || "unavailable") + " → " + (current || "unavailable");
  return el("section", {},
    el("b", {text: plainText("Recheck · " + row.name + " · " + row.reason)}),
    note(plainText(result("Submitted", row.previousSubmitted, row.submitted))),
    note(plainText(result("Independent", row.previousIndependent, row.independent))));
}

function comparison(context, target) {
  const delta = compareReview(context, target);
  if (delta.error) return note(delta.error);
  const {previous, olderPass, findings, inputs, submitted, reviewed, reruns, carries, limitations} = delta;
  return el("section", {},
    el("h4", {text: previous ? "Since last review" : "First recorded review"}),
    note(plainText((previous ? previous.verdict + " · " + previous.manifest_id + " → " : "") + target.manifest_id)),
    olderPass && note(plainText("Earlier pass · " + olderPass.manifest_id)),
    delta.stale && note("Stale evidence. The current acceptance revision differs from this submission."),
    el("ul", {}, ...inputs.map(bullet), ...limitations.map(bullet)),
    note("Other source path changes and environment details are unavailable in this history."),
    ...findings.map(changeRow),
    ...reruns.map(recheck),
    ...carries.map(c => el("details", {}, el("summary", {text: plainText("Reported carry · " +
      (c.name || c.ref.check_name || "Item " + (Number(c.item) + 1)) + " · " + c.reason)}),
      line("Original producer", c.ref.producer), line("Original submission", c.ref.target), line("Original digest", c.ref.sha256))),
    checkList("Submitted checks", submitted),
    target.verdict && checkList("Independent checks", reviewed),
    previous && checkList("Previous independent checks", previous.checks ?? []),
    previous && submission(context, delta.before, "Previous submission"),
    previous && el("details", {}, el("summary", {text: "Previous review evidence"}),
      line("Reviewer", previous.actor), line("Checks", previous.checks), line("Assessment", previous.review_assessment)));
}

function reviewCard(context, review) {
  const findings = collection(context, "findings").filter(row => row.first_review_id === review.id &&
    (!row.gate || row.gate === review.gate) && (!row.manifest_id || row.manifest_id === review.manifest_id));
  const resolutions = collection(context, "finding_resolutions");
  const manifest = collection(context, "manifests").find(row => row.id === review.manifest_id);
  return el("article", {className: "work-card"},
    el("h3", {text: plainText(review.gate) + " · " + plainText(review.verdict)}),
    comparison(context, review),
    line("Rationale", review.reason), line("Report", review.final_report),
    line("Blocked on", review.blocked_on), line("Assessment", review.review_assessment),
    line("Checks", review.checks), ...findings.map(row => findingCard(row, resolutions)),
    submission(context, manifest));
}

function readHistory(work, project, row) {
  let pages = 0;
  return currentTicket(work, project, row, () => {
    if (++pages >= 40) throw new Error("Comparison unavailable. Review history exceeds 40 pages.");
    return false;
  });
}

export function historyStep(row, request) {
  return action("Review history", "task_context", [], undefined, {
    inspect: true, run: (work, _, project) => readHistory(work, project, row),
    present(view, context) {
      const rows = collection(context, "reviews").filter(r => !request || r.review_request_id === request);
      const pending = collection(context, "review_requests").filter(r => (!request || request === r.id) &&
        context.open_review_requests?.some(open => open.id === r.id && open.gate === r.gate && open.manifest_id === r.manifest_id));
      const cards = pending.map(r => el("article", {className: "work-card"},
        el("h3", {text: plainText(r.gate + " · " + r.state)}), comparison(context, r),
        submission(context, collection(context, "manifests").find(m => m.id === r.manifest_id), "Current submission")));
      cards.push(...rows.map(r => reviewCard(context, r)));
      view.body.replaceChildren(...(cards.length ? cards : [note("No recorded verdicts or matching open submission.")]));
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
