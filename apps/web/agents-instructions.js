import {button, el, note} from "./dom.js";
import {supported} from "./desktop-workspace.js";
import {providerLabel} from "./conversations-view.js";
import {action, required} from "./owner-dialog.js";
import {exactRevision, ticketStep} from "./work-context.js";

const providers = ["codex", "claude", "gemini"];
export async function choices(context, role, work) {
  const policy = await work.readFresh("policy_get", {project_id: context.project_id});
  const config = policy.policy ?? policy;
  const rule = config.task_kind_overrides?.find(item => item.kind === context.task.kind);
  const eligible = rule?.roles?.[role] ?? config.roles?.[role];
  return providers.filter(p => eligible?.providers?.includes(p) && config.allowed_providers?.includes(p));
}

function openProvider(provider, status) {
  if (!providers.includes(provider) || !supported("open_provider")) return null;
  return button("Open " + providerLabel(provider), async () => {
    try {
      const result = await window.checklistDesktop.request("open_provider", {provider});
      status.textContent = result?.opened === true ? "App opened. Paste the instruction to continue." : "The app did not open.";
    } catch { status.textContent = "The app could not be opened."; }
  });
}

export function instructionView(view, {instruction, provider}) {
  const status = el("p", {attrs: {role: "status"}});
  const copy = button("Copy instruction", async () => {
    try { await navigator.clipboard.writeText(instruction); status.textContent = "Copied."; }
    catch { status.textContent = "Select the instruction and copy it manually."; }
  });
  view.body.replaceChildren(note("Preparing an instruction leaves claims and conversations unchanged.", "hint"),
    el("pre", {className: "owner-result", text: instruction, attrs: {tabindex: 0}}),
    el("div", {className: "owner-strip"}, copy, openProvider(provider, status)), status);
  copy.focus();
}

export function continuation(context, provider, session) {
  const {project_id, task, handler} = context;
  const target = {project_id, task_id: task.id};
  if (session && handler?.session_id && handler.session_id !== session) throw new Error("A different conversation holds this claim.");
  const read = "Read task_context with " + JSON.stringify(target) + ".";
  const claim = handler ? " Verify you hold attempt " + handler.id + " before using work_resume. Stop if the holder changed."
    : " Follow the current allowed actions and claim eligible work before making changes.";
  const review = handler?.phase === "review" ? " Review only the claimed package as an independent non-contributor. Read review_context and record the verdict with review_record." : "";
  return {provider, instruction: "Continue in " + providerLabel(provider) + ". " + read + claim + review};
}

export function continuationStep(row, only) {
  return ticketStep(row, "Prepare continuation", "continuation", async (context, work) => {
    const eligible = await choices(context, context.handler?.phase === "review" ? "reviewer" : "implementer", work);
    const providers = eligible.filter(provider => !only || only === provider);
    if (!providers.length) throw new Error("No provider is eligible for this work.");
    return action("Prepare draft", "continuation", [required("provider", "Provider", providers.map(p => [p, providerLabel(p)]))],
      undefined, {local: true, present: instructionView, run: (_, {provider}) => {
        if (!providers.includes(provider)) throw new Error("Choose an eligible provider.");
        return continuation(context, provider);
      }});
  });
}

// A routing preference applies project-wide. The existing policy approval flow applies the proposal separately.
export function routingStep() {
  return action("Propose project routing", "policy_get", [], undefined, {
    inspect: true, async next(work, _, project_id) {
      const settings = await work.readFresh("project_settings_get", {project_id});
      const {policy} = await work.readFresh("policy_get", {project_id});
      const options = ["coordinator", "implementer", "reviewer"].flatMap(role => {
        const eligible = policy.roles?.[role]?.providers ?? [];
        return providers.filter(p => eligible.includes(p) && policy.allowed_providers.includes(p))
          .map(p => [role + "/" + p, role + " · " + providerLabel(p)]);
      });
      if (!options.length) throw new Error("There are no eligible providers for this project.");
      return action("Propose preference", "policy_propose", [required("route", "Preferred provider", options)], ({route}) => {
        if (!options.some(([key]) => key === route)) throw new Error("Check the provider.");
        const [role, preferred_provider] = route.split("/");
        const {agent_rule_changes, ...proposed} = policy;
        proposed.roles = {...policy.roles, [role]: {...policy.roles[role], preferred_provider}};
        return {expected_revision: exactRevision(settings.revision), policy: proposed};
      }, {hint: "This proposes a project preference for future work. Apply the proposal separately in project settings.",
        show: receipt => receipt.result});
    },
  });
}
