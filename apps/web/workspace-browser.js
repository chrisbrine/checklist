import {openRequestInInbox} from "./detail-links.js";
import {scopedKey} from "./routes.js";
import {isCurrent} from "./workspace-agents-roster.js";
import {composer} from "./write-view.js";

export async function openTicket(app, project, id) {
  const {state} = app;
  await app.go({surface: "project", project, tab: "tickets"});
  if (app.state !== state || state.surface !== "project" || state.project !== project || state.tab !== "tickets" || state.selected) return;
  const row = {project_id: project, id};
  return app.open({kind: "ticket", project, id, title: "Ticket", row}, {dataset: {key: `ticket:${scopedKey(project, id)}`}});
}

export function openInbox(app, project, kind, id, query) {
  if (project && id) return openRequestInInbox({app}, {project_id: project, id, kind});
  app.state.inbox = {status: "open", project: project ?? "", text: query ?? ""};
  return app.go({surface: "inbox"});
}

/** A stale form must never send a message to a newly selected session. */
export function agentComposer(app, panel, agent) {
  const {writes} = app, {project_id: project, id} = agent;
  const key = `message:${scopedKey(project, id)}`;
  const selected = () => panel.agent?.project_id === project && panel.agent.id === id && panel.isListed && isCurrent(panel.agent);
  const allowed = () => selected() && writes.allowed(project, "message_send");
  if (!allowed()) return null;
  const render = () => { if (selected()) panel.draw(); };
  async function send(body) {
    if (!allowed()) return;
    const recipient = {kind: "session", session_id: id};
    const receipt = await writes.submit(key, "message_send", project, {recipient, body}, render);
    if (receipt && selected()) await panel.read().catch(() => {});
  }
  return composer({key, label: "Message to this agent", action: "Send message", writes, render, send,
    retry: () => allowed() && writes.retry(key, render)});
}
