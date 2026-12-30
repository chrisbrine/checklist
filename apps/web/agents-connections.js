import {action, required} from "./owner-dialog.js";
import {providerLabel, formatWhen} from "./conversations-view.js";
import {exactRevision} from "./work-context.js";

function operation(session) {
  if (session.owner_revoked) return ["ended", "revoked"].includes(session.state) ? "connection_allow" : null;
  return session.owner_reconnect_allowed || ["connected", "active"].includes(session.state) ? "connection_revoke" : null;
}

function address(session, task_id) {
  return {task_id, session_id: session.id, installation: session.installation,
    authorization_generation: session.authorization_generation, expected_revision: exactRevision(session.revision)};
}

function usable(s, project) {
  return s.project_id === project && s.id && s.role === "worker" && s.installation &&
    /^[1-9]\d*$/.test(s.authorization_generation) && ["codex", "claude", "gemini"].includes(s.provider);
}

async function sessions(work, project_id, task_id) {
  const rows = [], cursors = new Set();
  let cursor;
  do {
    const params = {project_id, task_id, include_ended: true, limit: 200};
    if (cursor) params.cursor = cursor;
    const reply = await work.readFresh("session_list", params);
    rows.push(...reply.sessions.filter(s => usable(s, project_id)));
    cursor = reply.next_cursor;
    if (cursors.has(cursor)) throw new Error("Reload the session list.");
    cursors.add(cursor);
  } while (cursor);
  return rows;
}

function diagnostics(result, project, target, provider) {
  const {expected_revision, ...scope} = target;
  if (result.project_id !== project || result.provider !== provider || result.revision !== expected_revision ||
      Object.keys(scope).some(key => result[key] !== scope[key])) throw new Error("The delivery target changed.");
  const observation = result.last_host_observation;
  return [providerLabel(provider) + " · " + target.session_id,
    "Readiness · " + result.readiness, "Delivery proof · " + (result.proof_level ?? "unknown"),
    result.missing_capability === "desktop_host_binding" ? "No verified desktop route." : "No current host readiness observation.",
    observation && "Last host observation · " + observation.status + " · " + formatWhen(observation.observed_at),
    "Saved messages remain available for pickup. Only an acknowledgment confirms receipt."].filter(Boolean).join("\n");
}

function confirmation(session, task, project) {
  const method = operation(session), allowing = method === "connection_allow";
  if (!method) throw new Error("Connection changes are unavailable.");
  const args = address(session, task);
  const label = allowing ? "Allow reconnection" : "Disconnect session";
  const hint = allowing ? "Earlier claims and deliveries stay fenced." : "Eligible claims return to the queue. Some reservations may need recovery.";
  return action(label, method, [], () => args, {
    hint: providerLabel(session.provider) + " · " + session.id + ". " + hint,
    async run(work) {
      if (!work.locked) {
        const fresh = (await sessions(work, project, task)).find(s => s.id === session.id);
        if (!fresh || operation(fresh) !== method || fresh.provider !== session.provider ||
          JSON.stringify(address(fresh, task)) !== JSON.stringify(args)) throw new Error("The session changed. Reopen it.");
      }
      return work.send(method, project, args);
    },
  });
}

export function connectionStep(task_id, change, selected) {
  return action(change ? "Manage session access" : "Check delivery readiness", "session_list", [], undefined, {
    inspect: true,
    async next(work, _, project) {
      const rows = (await sessions(work, project, task_id)).filter(s => !selected || s.id === selected);
      if (!rows.length) throw new Error("No verified conversation is available for this ticket.");
      const picker = required("session", "Conversation", rows.map(s => [s.id, [providerLabel(s.provider), s.label, s.id, s.state].filter(Boolean).join(" · ")]));
      const chosen = args => rows.find(s => s.id === args.session);
      if (change) return action("Check access", "session_list", [picker], undefined,
        {next: (_, args) => confirmation(chosen(args), task_id, project)});
      return action("Refresh readiness", "delivery_host_status", [picker], undefined, {local: true, show: reply => reply,
        async run(work, args) {
          const session = chosen(args), target = address(session, task_id);
          const reply = await work.readFresh("delivery_host_status", {project_id: project, ...target});
          return diagnostics(reply, project, target, session.provider);
        }});
    },
  });
}
