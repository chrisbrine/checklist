import {badge, button, disclosure, el, heading, note} from "./dom.js";
import {purposeLabel, record, when} from "./detail-view.js";
import {Lane, failureText, interrupted, settledFailure} from "./loader.js";
import {paths} from "./routes.js";
import {computerKey as machineKey, sessionKey} from "./workspace-agents-reads.js";

/** The grouped page that takes the place of this roster as soon as the workspace pages are registered (CL-904). Both name a row by the same key. */
export {AgentsPage} from "./workspace-agents.js";
export {machineKey};

function sessionRows(state, ctx) {
  if (!state || state.status === "loading") return [note("Loading sessions…", "hint")];
  if (state.error) return [note(state.error, "warning")];
  if (!state.rows.length) return [note("No sessions on this computer.", "hint")];
  return [el("ul", {className: "rows"}, ...state.rows.map(agent => el("li", {},
    el("button", {
      className: "row agent",
      attrs: {type: "button", "aria-current": ctx.selected === sessionKey(agent) ? "true" : null},
      data: {key: sessionKey(agent)},
      on: {click: event => ctx.onSession(agent, event.currentTarget)},
    },
    el("span", {className: "title", text: agent.label}),
    badge(agent.lifecycle, agent.lifecycle === "active" ? "active" : "neutral"),
    el("span", {className: "meta", text: [agent.provider, `Role: ${agent.role}`,
      agent.observation === "observed" ? "Observed" : "Observation unknown"].join(" · ")})))))];
}

/** Roster grouped by project, then computer; each computer expands to its sessions. */
export function rosterView(page, ctx) {
  if (!page.rows.length) return [note("No computers have agents in granted projects.")];
  const projects = new Map();
  for (const computer of page.rows) {
    const list = projects.get(computer.project_id) ?? [];
    list.push(computer);
    projects.set(computer.project_id, list);
  }
  return [...projects].map(([project, computers]) => el("section", {className: "status-section"},
    heading(3, ctx.projectName(project), `roster:${project}`),
    el("ul", {className: "rows"}, ...computers.map(computer => el("li", {className: "triage"}, disclosure({
      label: computer.label,
      key: machineKey(computer),
      expanded: ctx.expanded.has(machineKey(computer)),
      onToggle: () => ctx.onMachine(computer),
      extra: badge(`${computer.session_count} sessions`, "neutral"),
      content: () => sessionRows(ctx.sessions.get(machineKey(computer)), ctx),
    }))))));
}

function receivedItem(row, ctx) {
  const ack = row.acknowledged_at ? `Acknowledged ${when(row.acknowledged_at)}` : "Not acknowledged";
  return record({
    title: `${row.kind} from ${row.sender}`,
    badges: [
      row.purpose && badge(purposeLabel(row.purpose), row.purpose === "blocker" ? "warning" : "neutral"),
      row.expected_response_state && badge(`Reply: ${row.expected_response_state.replaceAll("_", " ")}`, "neutral"),
      badge(`Delivery: ${row.delivery_state}`, "neutral"),
      badge(ack, "neutral"),
    ],
    pairs: [
      ["Origin", row.origin],
      ["Action requested", row.action_requested],
      ["Ticket", row.task_id],
      ["When", when(row.created_at)],
    ],
    text: row.text_preview,
    truncated: row.truncated,
    children: [button("Read full message", event => ctx.onMessage(row, event.currentTarget),
      {className: "link", data: {key: `message:${row.message_id}:${row.id}`}})],
  });
}

/** One session's Received messages with an optional full plain-text message. */
export function receivedView(agent, state, ctx) {
  const nodes = [note(`${agent.provider} · ${agent.lifecycle} · ${ctx.projectName(agent.project_id)}`, "hint")];
  if (ctx.composer) nodes.push(ctx.composer);
  if (ctx.message) {
    nodes.push(el("section", {className: "message", attrs: {"aria-label": "Full message"}},
      el("h3", {text: "Full message", attrs: {tabindex: -1}, data: {key: "message:full"}}),
      ctx.message.error ? note(ctx.message.error, "warning") : el("pre", {className: "plain", text: ctx.message.text ?? "Loading…"}),
      button("Close message", ctx.onCloseMessage, {data: {key: "message:close"}})));
  }
  if (state.error) nodes.push(note(state.error, "warning"));
  if (state.rows.length) nodes.push(el("ul", {className: "records"}, ...state.rows.map(row => receivedItem(row, ctx))));
  else if (!state.error) nodes.push(note(state.status === "loading" ? "Loading…" : "No received messages.", "hint"));
  if (state.next) nodes.push(button("Load more", ctx.onMore, {data: {key: "more:received"}}));
  return nodes;
}

/** The reads of the Agents page behind each expanded computer. */
export class Roster {
  lane = new Lane();
  constructor(app) { this.app = app; }

  /** The reads that are on the screen now. */
  paths() {
    const {sessions, expanded} = this.app.state;
    return [...sessions.keys()].filter(key => expanded.has(key)).map(key => sessions.get(key).machine).map(([project, id]) => paths.agents(project, id, null));
  }

  /** Expand or collapse one roster computer, loading its sessions on first expansion. */
  async toggle(computer) {
    const {state} = this.app, key = machineKey(computer);
    if (state.expanded.has(key)) { state.expanded.delete(key); return this.app.main.render(); }
    state.expanded.add(key);
    state.sessions.set(key, {status: "loading", rows: [], machine: [computer.project_id, computer.id]});
    this.app.main.render();
    await this.app.run(this.lane, signal => this.#load(key, signal)).catch(error => {
      if (!interrupted(error)) state.sessions.set(key, {...state.sessions.get(key), status: "error", error: failureText(error)});
    });
    this.app.main.render();
  }

  async #load(key, signal) {
    const entry = this.app.state.sessions.get(key), [project, id] = entry.machine;
    const result = await this.app.reader.page(c => paths.agents(project, id, c), null, "decodeAgents", {project_id: project, machine_id: id}, signal);
    this.app.state.sessions.set(key, {...entry, status: "ready", rows: result.data.rows, error: null});
  }

  async reload(signal) {
    let failure = null;
    for (const key of this.app.state.sessions.keys()) {
      if (!this.app.state.expanded.has(key)) continue;
      try { await this.#load(key, signal); }
      catch (error) {
        if (interrupted(error)) throw error;
        if (!settledFailure(error)) failure ??= error;
        this.app.state.sessions.set(key, {...this.app.state.sessions.get(key), status: "error", error: failureText(error)});
      }
    }
    if (failure) { this.app.main.render("passive"); throw failure; }
  }
}
