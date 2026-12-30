import {button, el, facts, note} from "./dom.js";
import {Lane} from "./loader.js";
import {readPage} from "./read.js";
import {ownerAllowed} from "./owner-actions.js";
import {action, modal, openActions, required} from "./owner-dialog.js";
import {confirm, follow, inspect, receipt} from "./owner-admin-controls.js";

const method = "checklist_orchestrator_set";

function statusText(app, designation) {
  if (!designation) return "No installation orchestrator.";
  const {session_id, label, active, home_project_id} = designation;
  const project = app.state.projects.find(row => row.id === home_project_id);
  return [label ?? session_id, project?.name ?? home_project_id, active ? "Active" : "Inactive"].join(" · ");
}

function eligible(row, project) {
  return row.project_id === project && row.id && (!row.role || row.role === "worker") && !row.owner_revoked &&
    ["claude", "codex", "gemini", "t3"].includes(row.provider) && ["active", "connected"].includes(row.state) &&
    /^[1-9]\d*$/.test(row.authorization_generation);
}

async function roster(work, project_id) {
  const rows = [], seen = new Set();
  let cursor;
  do {
    const params = {project_id, limit: 200};
    if (cursor) params.cursor = cursor;
    const reply = await work.readFresh("session_list", params);
    rows.push(...reply.sessions.filter(row => eligible(row, project_id)));
    cursor = reply.next_cursor;
    if (seen.has(cursor)) throw new Error("Reload the session list.");
    seen.add(cursor);
  } while (cursor);
  return rows;
}

function saved(view, {result}) {
  const label = result.designation ? "Installation orchestrator designated." : "Installation designation revoked.";
  receipt(view, result, label, status());
}

function designate(projects, revision) {
  return action("Choose a session", "session_list", [required("home", "Project", projects.map(p => [p.id, p.name]))],
    undefined, {async next(work, {home}) {
      if (!projects.some(p => p.id === home)) throw new Error("Choose a current project.");
      const rows = await roster(work, home);
      if (!rows.length) throw new Error("No connected workers in this project. Check Agents, then reload.");
      const options = [["", "Choose a connected worker"], ...rows.map(s => [s.id, [s.label, s.provider, s.id].filter(Boolean).join(" · ")])];
      return action("Designate orchestrator", method, [required("session_id", "Session", options)], undefined, {
        hint: "This replaces the installation orchestrator across all projects. Ticket claims and Triage ownership stay unchanged.",
        async run(writer, {session_id}) {
          const selected = rows.find(s => s.id === session_id);
          const current = (await roster(writer, home)).find(s => s.id === session_id);
          if (!selected || !current || selected.authorization_generation !== current.authorization_generation ||
              selected.installation !== current.installation || !ownerAllowed(writer.app, home)) {
            throw new Error("This session changed. Reload the roster.");
          }
          return writer.send(method, null, {action: "designate", session_id, expected_revision: revision});
        }, present: saved,
      });
    }});
}

function showStatus(view, {revision, designation}) {
  const {app, body, dialog} = view;
  const text = statusText(app, designation);
  const projects = app.state.projects.filter(p => ownerAllowed(app, p.id) && !p.archived);
  const answer = designation?.owner_confirmation;
  body.replaceChildren(note(text, "notice"), follow(view, status(), "Reload status"));
  if (designation) {
    body.append(facts([["Session", designation.session_id], ["Confirmed by", answer ? "Owner answer" : "Owner designation"],
      ["Answer", answer?.answer_text], ["Answered", answer?.answered_at]]));
    body.append(follow(view, confirm("Revoke orchestrator", method, {action: "revoke", expected_revision: revision},
      "Remove installation-wide access for " + text + ". The conversation stays open.", {global: true, present: saved})));
  }
  if (projects.length) body.append(follow(view, designate(projects, revision)));
  body.append(el("h3", {text: "Pending requests"}),
    note("Answer a designation request in Needs You. Only the original requesting session can apply your completed answer. Reload here to verify it took effect.", "hint"),
    button("Open Needs You", () => {
      dialog.close();
      app.state.inbox = {status: "open", project: "", text: ""};
      void app.go({surface: "inbox"});
    }));
}

function status() {
  return inspect("Installation orchestrator", "checklist_orchestrator_get", async work => {
    const head = await work.page("/v1/orchestrator");
    if (!Number.isSafeInteger(head?.revision) || head.revision < 0 ||
        (head.designation !== null && !head.designation?.session_id)) throw new Error("Reload the installation status.");
    return head;
  }, showStatus);
}

export function orchestrator(app) {
  openActions(app, null, "Installation orchestrator", [status()]);
}

async function serviceStatus({app, dialog, body}) {
  const lane = new Lane();
  const status = note("Checking service…", "notice");
  body.prepend(status);
  dialog.addEventListener("close", () => lane.abort(), {once: true});
  try {
    const {data} = await app.run(lane, async signal => JSON.parse(await readPage("/v1/service", signal)));
    if (!dialog.open || !app.session.active) return;
    status.textContent = typeof data?.version === "string" ? "Service connected · " + data.version : "Service version unavailable.";
  } catch {
    if (dialog.open) status.textContent = "Could not check the service. Check your connection and reopen this panel.";
  }
}

export function sessionHelp(app) {
  const view = modal(app, "Agent sessions and setup");
  const {body} = view;
  if (ownerAllowed(app)) void serviceStatus(view);
  body.append(el("h3", {text: "Connect an agent"}),
    note("Open the project folder in an enrolled Codex, Claude or Gemini conversation. Ask the agent to check its Checklist connection and confirm the project before claiming a ticket."),
    note("Check Agents for the conversation and its connection status. A saved or queued message still needs pickup. Only an acknowledgment confirms receipt."),
    el("h3", {text: "If the project is missing"}),
    note("Check the enrolled machine and workspace under Project settings. Use the binding instructions there from the intended project folder, then reconnect the conversation."),
    note("A workspace binding does not claim work. Start a conversation in its provider. Checklist cannot start or open one in T3."),
    note("For app version and update status, open Appearance and updates.", "hint"));
}
