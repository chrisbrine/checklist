import {el, button, note} from "./dom.js";
import {plainText} from "./conversations-view.js";

function reviewDetails(row, select) {
  const values = [["Outcome", row.verdict], ["Rationale", row.reason ?? row.rationale], ["Report", row.final_report ?? row.report],
    ["Finding", row.description ?? row.text], ["Resolution", row.resolution], ["Waiver", row.waived_reason]];
  const manifest = row.target_manifest_id ?? row.manifest_id;
  const lines = values.filter(([, value]) => typeof value === "string" && value).map(([name, value]) =>
    el("p", {className: "small work-subline", text: name + " · " + plainText(value)}));
  if (!manifest && !lines.length) return null;
  return el("details", {className: "work-card"}, el("summary", {text: plainText(row.gate ?? row.severity ?? "Review") + " · " + plainText(row.state)}),
    ...lines, manifest && select ? button("Open reviewed submission", () => select(manifest)) : null);
}

function criterion(item) {
  const proof = [...(item.required_proof ?? [])];
  if (item.required_council) proof.push("Council " + item.required_council);
  return note(plainText(item.text ?? item) + " · " + (proof.join(", ") || "Standard review"), "small work-subline");
}

function summary(owner, row) {
  const panel = el("div", {attrs: {role: "status", "aria-label": "Required proof"}, text: "Loading required proof…"});
  owner.requirements(row).then(items => {
    if (!owner.active || !Array.isArray(items)) throw new Error("Missing acceptance criteria");
    panel.replaceChildren(...(items.length ? items.map(criterion) : [note("No acceptance criteria.")]));
  }).catch(() => { panel.textContent = "Required proof unavailable. Refresh this ticket to check."; });
  return panel;
}

export function reviewPanel(data, select) {
  const owner = data.host?.owner;
  if (!owner?.active) return null;
  const ask = (label, form) => button(label, () => void owner.ask("review_form",
    {project_id: data.projectId, task_id: data.taskId, form}), {className: "work-btn"});
  return el("section", {className: "work-section", attrs: {"aria-label": "Ticket review"}},
    el("h3", {text: "Ticket review"}), summary(owner, data.detail.summary),
    el("div", {className: "work-actions-row"}, ask("Edit requirements…", "requirements"), ask("Review history…", "inspect"),
      ask("Prepare reviewer…", "prepare"), ask("Retry review…", "retry"),
      ask("Prepare verdict…", "verdict")),
    ...data.review.rows.map(row => reviewDetails(row, select)));
}
