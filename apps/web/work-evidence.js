import {field, required, action} from "./owner-dialog.js";
import {parseTestResults, renderTestResults} from "./test-results.js";
import {exactRevision, offered, ticketStep} from "./work-context.js";

function reportCheck(report) {
  if (report.failed) return "failed";
  if (report.other || report.warnings.length || !report.passed || report.skipped) return "not_run";
  return "passed";
}

function previewReport(form) {
  const output = document.createElement("div");
  output.setAttribute("role", "status");
  const input = form.elements.namedItem("test_report");
  input.after(output);
  input.addEventListener("input", () => {
    output.replaceChildren();
    if (!input.value.trim()) return;
    try {
      const report = parseTestResults(input.value);
      const draw = showFailures => output.replaceChildren(renderTestResults(report, {showFailures, onToggleFailures: draw}));
      draw(false);
    } catch (error) { output.textContent = error.message; }
  });
}

function artifact(item) {
  if (!item?.artifact_id || !/^[0-9a-f]{64}$/.test(item.sha256)) throw new Error("Check the artifact and digest for each playtest file.");
}

function validateBundle(bundle) {
  if (!bundle?.build?.build_id || !bundle.build.platform || !bundle.build.version ||
      !Array.isArray(bundle.screenshots) || !Array.isArray(bundle.state_files)) {
    throw new Error("Include the build, platform, version, log, scenario, screenshots and state files.");
  }
  if (!bundle.state_files.length || !bundle.screenshots.length) throw new Error("Include at least one state file and one screenshot.");
  const files = [bundle.build, bundle.log, bundle.scenario, ...bundle.screenshots, ...bundle.state_files];
  files.forEach(artifact);
  if (files.length > 100 || new Set(files.map(row => row.artifact_id)).size !== files.length) {
    throw new Error("Choose up to 100 distinct playtest files.");
  }
}

function baseManifest(decision, manifest) {
  if (decision) return {kind: "decision", decision: {text: decision}};
  if (!manifest || typeof manifest !== "object" || Array.isArray(manifest)) {
    throw new Error("Check the JSON in Current source or artifact manifest.");
  }
  return {...manifest};
}

export function manifestFor({evidence_manifest, decision, test_report, measures, playtest_bundle}) {
  const manifest = baseManifest(decision, evidence_manifest);
  if (test_report) {
    const report = parseTestResults(test_report);
    const check = {name: report.format, result: reportCheck(report),
      label: report.total + " tests, " + report.failed + " failed, " + report.skipped + " skipped"};
    manifest.checks = [...(manifest.checks ?? []), check];
  }
  if (measures) {
    if (!Array.isArray(measures) || measures.some(m => !m.name || !m.unit || ![m.before, m.after, m.limit].every(Number.isFinite))) {
      throw new Error("Give each measure a name, unit, before, after and limit.");
    }
    manifest.measures = measures;
  }
  if (playtest_bundle !== undefined) manifest.playtest_bundle = playtest_bundle;
  if (manifest.playtest_bundle !== undefined) validateBundle(manifest.playtest_bundle);
  return manifest;
}

function evidenceForm(context, decision) {
  const {task, direction_cursor} = context;
  const {attempt_id} = offered(context);
  const source = decision ? [required("decision", "Recorded decision", "area")] : [
    required("evidence_manifest", "Current source or artifact manifest", "json"),
    field("test_report", "Test output (NUnit, TRX or XCTest)", "area"),
    field("measures", "Measures with name, unit, before, after and limit", "json"),
    field("playtest_bundle", "Playtest build, log, scenario, screenshots and state files", "json"),
  ];
  // final_report is agent-authored. A signed owner submits only the evidence and its coverage.
  return action("Submit evidence", "work_submit", [...source,
    required("acceptance_evidence", "Evidence for each criterion (numbered from zero)", "json")],
  ({acceptance_evidence, ...input}) => ({
    attempt_id, expected_revision: exactRevision(task.revision), acceptance_revision: exactRevision(task.acceptance_revision),
    direction_cursor, evidence_manifest: manifestFor(input), acceptance_evidence,
  }), {prepare: decision ? undefined : previewReport,
    hint: (task.acceptance ?? []).map((item, i) => i + " · " + (item.text ?? item)).join(" • ")});
}

export function evidenceStep(row, decision) {
  return ticketStep(row, decision ? "Submit recorded decision" : "Submit current evidence", "work_submit",
    context => evidenceForm(context, decision));
}
