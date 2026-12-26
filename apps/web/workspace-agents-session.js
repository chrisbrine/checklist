/* One session beside the list: its current work and what it received, together after one press. What is verified, reported or unknown stands under Details. */
import {button, el, note} from "./dom.js";
import {showDetail, ui} from "./layout.js";
import {Lane, interrupted} from "./loader.js";
import {paths} from "./routes.js";
import {ago, contactMark, exactTime, fold, mark, timeMark, words} from "./workspace-agents-pieces.js";
import {redraw} from "./workspace-agents-place.js";
import {PagedList, isGone, sessionKey, sources} from "./workspace-agents-reads.js";
import {receivedNodes} from "./workspace-agents-received.js";
import {isCurrent, stateOf, workOf} from "./workspace-agents-roster.js";

const proofs = {
  verified: {word: "Verified", sign: "accept"},
  reported: {word: "Reported", sign: "wait"},
  stated: {word: "Stated", sign: "wait"},
  unknown: {word: "Unknown", sign: "stale"},
};
const platforms = {macos: "macOS", linux: "Linux", windows: "Windows"};
const roles = {implementer: "Implementation", reviewer: "Review", orchestrator: "Orchestration"};
const computerChanges = [["grant", "Give full access…"], ["rename", "Rename computer…"], ["revoke", "Revoke computer…"]];

/** The computer of a session. Only a machine that the server verified has a link, and its name can still be what the computer said about itself. */
function computerFact(agent, computer) {
  if (!agent.machine_id || !computer) return ["Computer", "No verified computer", "unknown"];
  return ["Computer", computer.label, {reported: "reported", derived: "unknown"}[computer.name_source] ?? "verified"];
}

const saidFact = (name, value, shown = value) => [name, value ? shown : null, value ? "reported" : "unknown"];

/** Every fact with how the server knows it. Nothing that a computer or an agent said becomes a link. */
export function knownFacts(agent, computer) {
  const {stated_role: stated, last_contact: contact} = agent, isSeen = agent.observation === "observed";
  return [
    computerFact(agent, computer),
    saidFact("Platform", computer?.platform ?? agent.platform, platforms[computer?.platform ?? agent.platform] ?? words(computer?.platform ?? agent.platform)),
    saidFact("Environment", agent.environment),
    ["Last contact", isSeen ? exactTime(contact) ?? "Seen, without a time" : "No verified contact", isSeen ? "verified" : "unknown"],
    ["Role", agent.role ? words(agent.role) : null, agent.role ? "verified" : "unknown"],
    ...(stated ? [["Stated role", [words(stated.role), stated.note, ago(stated.stated_at)].filter(Boolean).join(" · "), "stated"]] : []),
  ];
}

function workRow(work, {ports}) {
  const open = {ticket: ports.openTicket, triage: ports.openTriage}[work.kind], key = `work:${work.kind}:${work.id}`;
  const lines = [el("span", {className: "key", text: work.key}), el("span", {className: "title", text: work.title}),
    el("span", {className: "small work-facts"}, el("span", {text: [roles[work.role] ?? words(work.role), words(work.state)].filter(Boolean).join(" · ")}), timeMark(work.since))];
  const row = open ? el("button", {className: "work-row", attrs: {type: "button"}, data: {key}, on: {click: () => open(work.project_id, work.id)}}, ...lines) : el("div", {className: "work-row"}, ...lines);
  return el("li", {data: {item: key}}, row);
}

export class SessionPanel {
  agent = null;
  notes = null;
  texts = new Map();
  /** Whether the session still stands in the list. Silence never ends one, so an open session stays open without it. */
  isListed = true;
  #folds = new Set();
  #lanes = new Map();

  constructor(page) { this.page = page; }

  get key() { return this.agent && sessionKey(this.agent); }

  #reset(agent = null) {
    this.notes?.abort();
    for (const lane of this.#lanes.values()) lane.abort();
    this.#lanes.clear();
    this.#folds.clear();
    Object.assign(this, {agent, texts: new Map(), isListed: true, notes: null});
    if (!agent) return;
    const {project_id: project, id} = agent;
    this.notes = new PagedList(this.page.app, () => sources.received(project, id), isGone);
  }

  /** Opens a session. Its work is known already, so it shows before the notes are read. */
  open(agent) {
    this.#reset(agent);
    showDetail(agent.label);
    this.draw(false);
    document.getElementById("detail").scrollTop = 0;
    return this.read().catch(() => {});
  }

  clear() {
    this.#reset();
    ui.detailBody.replaceChildren();
    ui.detailHeading.textContent = "";
    ui.shell.dataset.view = "list";
  }

  paths() { return this.agent ? [paths.received(this.agent.project_id, this.agent.id, null)] : []; }

  async read() {
    const {notes} = this;
    if (!notes) return;
    try { await notes.read(); } finally { this.#settled(notes); }
  }

  moreNotes() {
    const {notes} = this;
    void notes.more().catch(() => {}).finally(() => this.#settled(notes));
    this.draw();
  }

  /** The text of a note that went away goes too. */
  #settled(notes) {
    if (this.notes !== notes) return;
    const left = new Set(notes.rows.map(row => row.id));
    for (const id of this.texts.keys()) if (!left.has(id)) this.texts.delete(id);
    this.draw();
  }

  isOpen(key) { return this.#folds.has(key); }

  toggle(key) {
    if (!this.#folds.delete(key)) this.#folds.add(key);
    this.draw();
  }

  /** The whole text of a note. What the list has is the text already, unless it was cut. */
  toggleNote(id) {
    this.toggle(`note:${id}`);
    if (this.isOpen(`note:${id}`) && this.texts.get(id)?.text === undefined) void this.readText(id);
  }

  async readText(id) {
    const {agent, texts, page: {app}} = this, row = this.notes.rows.find(one => one.id === id);
    if (!row?.truncated) return;
    const lane = this.#lanes.get(id) ?? new Lane(), path = paths.message(agent.project_id, agent.id, row.message_id);
    this.#lanes.set(id, lane);
    texts.set(id, {});
    this.draw();
    try {
      const text = await app.run(lane, signal => app.reader.text(path, signal));
      if (texts.has(id)) texts.set(id, {text});
    } catch (error) {
      if (interrupted(error)) return;
      if (texts.has(id)) texts.set(id, {error});
    }
    if (this.texts === texts) this.draw();
  }

  draw(isPassive = true) {
    if (this.agent) redraw(ui.detailBody, this.#nodes(), {isPassive, announce: text => this.page.app.notify(text)});
  }

  /** The app has a composer of its own. In a browser the one that this browser may use opens here. */
  #sendButton(composer) {
    const {agent, page: {ports}} = this;
    if (!isCurrent(agent) || !(ports.sendNote || composer)) return null;
    const press = () => (ports.sendNote ? ports.sendNote({project: agent.project_id, session: agent.id, ticket: null}) : this.#compose());
    return button("Send note", press, {data: {key: "session:send"}, attrs: {"aria-expanded": ports.sendNote ? null : String(this.isOpen("compose"))}});
  }

  #compose() {
    this.toggle("compose");
    if (this.isOpen("compose")) ui.detailBody.querySelector("textarea")?.focus();
  }

  #nodes() {
    const {agent, page} = this, {ports} = page, work = workOf(agent), composer = ports.sendNote ? null : ports.composer?.(agent);
    return [
      el("div", {className: "session-head", data: {item: "part:head"}}, el("span", {className: "session-state"}, mark(stateOf(agent)), el("span", {className: "small", text: words(agent.provider)}), contactMark(agent.last_contact)), this.#sendButton(composer)),
      this.isListed ? null : note("This session is not in the list any more. What you see here is the last known state.", "part-note"),
      composer && this.isOpen("compose") ? el("div", {data: {item: "part:composer"}}, composer) : null,
      el("section", {className: "panel-part", data: {item: "part:work"}}, el("div", {className: "group-head"}, el("h3", {text: "Current work", attrs: {tabindex: -1}}),
        work.length && ports.openWork ? button("Show in Tickets", () => ports.openWork(agent.project_id, agent.id), {className: "link", data: {key: "work:list"}}) : null),
      work.length ? el("ul", {className: "sheet"}, ...work.map(item => workRow(item, page))) : note("No current work.", "part-note")),
      receivedNodes(this),
      fold({key: "session:details", level: 3, className: "panel-part", name: el("span", {text: "Details"}), isOpen: this.isOpen("session:details"), onToggle: () => this.toggle("session:details"), content: () => this.#details()}),
    ];
  }

  #details() {
    const {agent, page} = this, {ports} = page, computer = page.computerOf(agent);
    const known = knownFacts(agent, computer).map(([name, value, proof]) => el("div", {}, el("dt", {text: name}), value && el("dd", {text: value}), el("dd", {className: "proof"}, mark(proofs[proof]))));
    const change = agent.machine_id && ports.changeComputer;
    return [el("dl", {className: "proofs"}, ...known), change ? el("div", {className: "computer-changes"}, ...computerChanges.map(([kind, text]) =>
      button(text, () => change(kind, {project: agent.project_id, machine: agent.machine_id}), {className: kind === "revoke" ? "danger" : "", data: {key: `computer:${kind}`}}))) : null];
  }
}
