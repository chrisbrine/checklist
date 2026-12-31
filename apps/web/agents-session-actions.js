import {button, el} from "./dom.js";
import {ownerAllowed} from "./owner-actions.js";
import {action, field, openActions, required} from "./owner-dialog.js";
import {connectionStep} from "./agents-connections.js";
import {choices, continuation, instructionView} from "./agents-instructions.js";
import {currentTicket, foundAttempt} from "./work-context.js";
import {prepareReview} from "./review-actions.js";
import {sources} from "./workspace-agents-reads.js";
import {isCurrent} from "./workspace-agents-roster.js";

const closed = new Set(["done", "completed", "canceled", "cancelled"]);
function sameSession(panel, agent) {
  return panel.agent?.id === agent.id && panel.agent.project_id === agent.project_id &&
    panel.agent.provider === agent.provider && panel.isListed && isCurrent(panel.agent);
}

function checkSession(panel, agent) {
  if (!sameSession(panel, agent)) throw new Error("The conversation changed. Select the recipient again.");
}

async function liveTicket(work, agent, id) {
  const project_id = agent.project_id;
  const context = await work.readFresh("task_context", {project_id, task_id: id});
  const task = context.task;
  if (context.project_id !== project_id || task?.project_id !== project_id || task.id !== id ||
      task.trashed || task.archived || !task.status_category || closed.has(task.status_category)) {
    throw new Error("This ticket has closed or changed. Reopen the conversation.");
  }
  return context;
}

export function sessionNote(panel, agent, ticket) {
  const recipient = {kind: "session", session_id: agent.id};
  const fields = [required("body", "Note", "area"), field("requires_action", "Ask for action", "checkbox")];
  return action("Send message", "message_send", fields, undefined, {
    hint: "To " + agent.label + (ticket ? " · " + ticket : " · No ticket"),
    draftScope: ["session", agent.id, ticket ?? null],
    async run(work, args) {
      // A lost reply may itself have closed the ticket. Only replay the already admitted intent.
      if (!work.locked) {
        checkSession(panel, agent);
        if (ticket) await liveTicket(work, agent, ticket);
        checkSession(panel, agent);
      }
      const receipt = await work.send("message_send", agent.project_id, {...args, recipient, ...(ticket ? {task_id: ticket} : {})});
      if (sameSession(panel, agent)) void panel.read().catch(() => {});
      return receipt;
    },
  });
}

export function sendToSession(panel, ticket) {
  const {page, agent} = panel;
  if (page.ports.sendNote) return page.ports.sendNote({project: agent.project_id, session: agent.id, ticket});
  if (sameSession(panel, agent)) openActions(page.app, agent.project_id, "Send note", [sessionNote(panel, agent, ticket)]);
}

function workPrompt(panel, agent, item, review) {
  const label = review ? "Prepare independent review" : "Prepare continuation";
  return action(label, "task_context", [], undefined, {
    inspect: true,
    async next(work) {
      const context = await currentTicket(work, agent.project_id, item, foundAttempt);
      checkSession(panel, agent);
      if (review) {
        const form = await prepareReview(context, work);
        if (!form.fields[1].type.some(([id]) => id === agent.provider)) throw new Error("This provider cannot review the ticket.");
        form.fields[1].value = agent.provider;
        return form;
      }
      const role = context.handler?.phase === "review" ? "reviewer" : "implementer";
      if (!(await choices(context, role, work)).includes(agent.provider)) throw new Error("This provider cannot continue the work.");
      const draft = continuation(context, agent.provider, agent.id);
      return action("Show instruction", "continuation", [], undefined, {inspect: true, run: () => draft, present: instructionView});
    },
  });
}

function triagePrompt(panel, agent, item) {
  return action("Prepare Triage instruction", "triage_overview", [], undefined, {
    inspect: true, present: instructionView,
    async run(work) {
      const target = {project_id: agent.project_id, triage_id: item.id};
      const reply = await work.readFresh("triage_overview", target);
      checkSession(panel, agent);
      if (reply.project_id !== agent.project_id || reply.triage?.id !== item.id ||
          !panel.agent.work.some(row => row.kind === "triage" && row.id === item.id)) throw new Error("The Triage changed.");
      return {provider: agent.provider, instruction: "Read triage_overview with " + JSON.stringify(target) +
        ". Check the current orchestrator, claims, open reviews and blockers before coordinating the next step. Preserve independent review."};
    },
  });
}

export function sessionActions(panel, item) {
  const {agent, page} = panel;
  if (!ownerAllowed(page.app, agent.project_id) || !sameSession(panel, agent) || item.project_id !== agent.project_id) return null;
  const forms = item.kind === "triage" ? [triagePrompt(panel, agent, item)] :
    [sessionNote(panel, agent, item.id), workPrompt(panel, agent, item, false), workPrompt(panel, agent, item, true),
      connectionStep(item.id, false, agent.id), connectionStep(item.id, true, agent.id)];
  function show(actions) {
    if (sameSession(panel, agent)) openActions(page.app, agent.project_id, item.key, actions);
  }
  const menu = button("Conversation actions…", () => show(forms),
    {className: "link", data: {key: "agent-actions:" + item.id}});
  if (item.kind === "triage") return menu;
  return el("span", {className: "session-shortcuts"},
    button("Send note", () => show([forms[0]]), {className: "link", data: {key: "agent-note:" + item.id}}), menu);
}

async function findRow(work, source, match) {
  const seen = new Set();
  let cursor;
  do {
    const result = await work.page(source.build(cursor));
    const row = result.rows.find(match);
    if (row) return row;
    cursor = result.next_cursor;
    if (seen.has(cursor)) throw new Error("Refresh the computer list.");
    seen.add(cursor);
  } while (cursor);
  throw new Error("The selected computer is no longer verified.");
}

// The grouped computer ID is display-only. Resolve the issuer by the exact session in the original roster.
async function resolveIssuer(work, agent) {
  const project = agent.project_id;
  const member = await findRow(work, sources.sessions({project, hasWork: false}),
    session => session.id === agent.id && session.project_id === project);
  if (!member.machine_id || member.machine_id === "unknown" || member.machine_id === agent.machine_id ||
      member.work || member.provider !== agent.provider || !isCurrent(member)) {
    throw new Error("The session moved or has no verified issuer.");
  }
  return member.machine_id;
}

export function grantControl(panel, computer) {
  const {page, agent} = panel;
  if (page.ports.changeComputer || !computer || !agent.machine_id || !ownerAllowed(page.app, agent.project_id)) return null;
  const valid = () => sameSession(panel, agent) && panel.agent.machine_id === agent.machine_id && page.lookUp(panel.key)?.isCertain;
  if (!valid()) return null;
  const form = action("Check computer", "issuer_grants", [], undefined, {inspect: true, async next(work) {
    const issuer_id = await resolveIssuer(work, agent);
    if (!valid()) throw new Error("The computer changed.");
    return action("Grant full access", "issuer_grants", [], undefined, {
      hint: "Give " + computer.label + " (" + issuer_id + ") full access across all projects.",
      async run(work) {
        if (!work.locked && (await resolveIssuer(work, agent) !== issuer_id || !valid())) throw new Error("The computer changed.");
        return work.send("issuer_grants", null, {capabilities: ["full"], all_projects: true}, {issuer_id});
      },
    });
  }});
  return button("Grant full access…", () => openActions(page.app, agent.project_id, "Computer access", [form]),
    {data: {key: "grant:" + agent.id}});
}
