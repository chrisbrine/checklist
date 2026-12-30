import {el, facts, note} from "./dom.js";
import {action, field, required} from "./owner-dialog.js";
import {captureKinds} from "./ticket-preferences.js";
import {exactRevision} from "./work-context.js";
import {detail, digest, follow, integer, resultOf, settingsStep} from "./owner-admin-controls.js";

const providers = ["codex", "claude", "gemini"];
const roles = ["coordinator", "implementer", "reviewer"];
const modes = [["future_attempts", "Future attempts only"], ["checkpoint_active", "Include active work at checkpoint"]];
const gates = [["review", "Require independent review"], ["human_approval", "Require owner approval"]];
const types = ["reviewer_report", "source_capture", "image", "text_record"];
const reason = required("reason", "Reason for applying", "area");

function roleFields(policy, role) {
  const rule = policy.roles[role];
  return [required(role, role + " providers", "list", rule.providers.join(", ")),
    field(role + "_preferred", role + " preference", [["", "No preference"], ...providers], rule.preferred_provider ?? ""),
    field(role + "_models", role + " preferred models", "lines", rule.preferred_models?.join("\n"))];
}

function choices(values, valid, label) {
  if (!Array.isArray(values) || !values.length || new Set(values).size !== values.length ||
      !values.every(v => valid.includes(v))) throw new Error("Check providers for " + label + ".");
  return values;
}

function roleRule(input, role, allowed) {
  const selected = choices(input[role], allowed, role);
  const preferred_provider = input[role + "_preferred"] ?? null;
  if (preferred_provider && !selected.includes(preferred_provider)) throw new Error("Enable the preferred " + role + " provider.");
  const preferred_models = input[role + "_models"];
  if (preferred_models.length > 8 || new Set(preferred_models).size !== preferred_models.length) {
    throw new Error("Choose up to eight unique models for " + role + ".");
  }
  return [role, {providers: selected, preferred_provider, preferred_models}];
}

function workflowFields(policy) {
  return [
    required("routing_preset", "Routing preset", ["shared", "claude_coordinates", "codex_led"], policy.routing_preset),
    field("reset", "Use preset routing instead of the role choices below", "checkbox"),
    ...providers.map(p => field(p, "Enable " + p, "checkbox", policy.allowed_providers.includes(p))),
    ...roles.flatMap(role => roleFields(policy, role)),
    ...gates.map(([name, label]) => field(name, label, "checkbox", policy.required_gates.includes(name))),
    field("human", "Allow human decision evidence", "checkbox", policy.allow_human_decision_evidence),
    required("batch", "When a ticket passes", [["complete_passing_independently", "Complete independently"],
      ["hold_passing_for_batch", "Hold for the batch"]], policy.review_batch_policy),
    {...integer("max_parallel", "Maximum parallel attempts", policy.max_parallel, 1, 20), required: false},
    field("lane_capacities", "Lane capacities", "json", policy.lane_capacities),
    field("task_kind_overrides", "Ticket type overrides for gates, roles and human evidence", "json", policy.task_kind_overrides),
  ];
}

function workflow(input, policy) {
  const enabled = choices(providers.filter(p => input[p]), providers, "this project");
  const selected = input.task_kind_overrides ?? [];
  if (!Array.isArray(selected) || !selected.every(row => captureKinds.includes(row?.kind)) ||
      new Set(selected.map(row => row.kind)).size !== selected.length) throw new Error("Use one override per ticket type.");
  const next = {...policy, routing_preset: input.routing_preset, allowed_providers: enabled,
    required_gates: gates.map(([name]) => name).filter(name => input[name]),
    review_batch_policy: input.batch, allow_human_decision_evidence: input.human,
    task_kind_overrides: selected, max_parallel: input.max_parallel, lane_capacities: input.lane_capacities};
  if (input.reset) delete next.roles;
  else next.roles = Object.fromEntries(roles.map(role => roleRule(input, role, enabled)));
  return next;
}

function requirementFields(rule) {
  return [
    field("inherit", "Remove this rule and inherit the default", "checkbox"),
    field("reject_bar", "When to reject", "area", rule?.reject_bar),
    field("checks", "Acceptance checks, one object per check with id and text", "json", rule?.checks ?? []),
    ...types.map(type => field(type, "Require " + type.replaceAll("_", " "), "checkbox",
      rule?.required_evidence_types.includes(type))),
  ];
}

function updateRequirement(policy, kind, input) {
  const config = {...policy.review_requirements};
  const checks = input.checks ?? [];
  if (!input.inherit && (!input.reject_bar || !Array.isArray(checks) || checks.length > 20 ||
      !checks.every(row => row?.id?.trim() && row.text?.trim()) || new Set(checks.map(row => row.id)).size !== checks.length)) {
    throw new Error("Enter a rejection rule and up to twenty checks with unique IDs and text.");
  }
  const requirement = {checks, reject_bar: input.reject_bar, required_evidence_types: types.filter(type => input[type])};
  if (kind === "default") {
    if (input.inherit) delete config.default;
    else config.default = requirement;
  } else {
    config.kind_overrides = (config.kind_overrides ?? []).filter(row => row.kind !== kind);
    if (!input.inherit) config.kind_overrides.push({kind, requirement});
  }
  return {...policy, review_requirements: config};
}

function apply(id, hash, expected_revision) {
  return action("Apply policy", "policy_apply", [reason], ({reason}) => ({
    proposal_id: id, digest: hash, expected_revision, reason,
  }), {hint: "Apply the reviewed proposal to this project. Changes since preview require a new proposal.", show: resultOf});
}

function impact(view, preview) {
  const {project_revision, mode, active_rounds, affected_tasks, denied_future_claims, submitted_rounds} = preview;
  view.body.replaceChildren(el("h3", {text: "Proposed policy"}),
    note("No rules have changed. Review the impact before applying.", "notice"),
    facts([["Applies to", modes.find(([key]) => key === mode)[1]], ["Affected tickets", affected_tasks.length],
      ["Active rounds", active_rounds.length], ["Submitted rounds", submitted_rounds.length],
      ["Future claims denied", denied_future_claims.length]]),
    note(preview.warning, "hint"), detail("Review rules, affected tickets and proposal receipt", preview));
  if (mode === "checkpoint_active" && submitted_rounds.length) {
    view.body.append(note("Submitted rounds prevent applying this change to active work. Propose for future attempts instead.", "warning"));
  } else view.body.append(follow(view, apply(preview.id, preview.digest, project_revision)));
}

function proposal(current, policy, fields, build, hint) {
  const expected_revision = exactRevision(current.revision);
  return action("Save proposal and preview", "policy_propose", [...fields, required("mode", "Apply to", modes)],
    input => ({policy: build(input, policy), expected_revision, mode: input.mode}), {
      hint, async run(work, args, project) {
        const {result} = await work.send("policy_propose", project, args);
        if (result?.project_id !== project || result.project_revision !== expected_revision ||
            result.mode !== args.mode || result.state !== "proposed" || !result.id || !digest.test(result.digest) ||
            result.policy_revision !== exactRevision(current.policy_revision)) throw new Error("Proposal changed. Reload settings.");
        return result;
      }, present: impact,
    });
}

async function loadPolicy(work, current) {
  const result = await work.readFresh("policy_get", {project_id: current.id});
  if (exactRevision(result.revision) !== exactRevision(current.policy_revision)) throw new Error("Project policy changed. Reload it.");
  const copy = {...result.policy};
  // These are controlled by the trusted settings switch and by server-side assignment.
  delete copy.agent_rule_changes;
  delete copy.coordinator_session_id;
  return copy;
}

function requirements(current, policy) {
  const options = [["default", "Project default"], ...captureKinds];
  return action("Edit review rule", "policy_get", [required("kind", "Applies to", options)], undefined, {
    next(_, {kind}) {
      const config = policy.review_requirements ?? {};
      const rule = kind === "default" ? config.default : config.kind_overrides?.find(row => row.kind === kind)?.requirement;
      return proposal(current, policy, requirementFields(rule), input => updateRequirement(policy, kind, input),
        "Review requirements for " + kind + ". Other ticket types keep their rules.");
    },
  });
}

export function policyControls() {
  return [
    settingsStep("Workflow and routing", async (current, _, work) => {
      const policy = await loadPolicy(work, current);
      return proposal(current, policy, workflowFields(policy), workflow,
        "Choose enabled providers for each role. A saved proposal previews the effect on tickets before you apply it.");
    }),
    settingsStep("Review requirements", async (current, _, work) => requirements(current, await loadPolicy(work, current))),
  ];
}
