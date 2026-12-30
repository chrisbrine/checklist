/* One session beside the list: its current work and what it received, together after one press. What is verified, reported or unknown stands under Details. */
import {grantControl, sendToSession, sessionActions} from "./agents-session-actions.js";
import {ownerAllowed} from "./owner-actions.js";
import {providerLabel} from "./conversations-view.js";
import {button, el, note} from "./dom.js";
import {showDetail, ui} from "./layout.js";
import {Lane, interrupted} from "./loader.js";
import {paths, scopedKey} from "./routes.js";
import {ago, contactMark, exactTime, fold, mark, timeMark, words} from "./workspace-agents-pieces.js";
import {redraw} from "./workspace-agents-place.js";
import {PagedList, answered, isDenied, isGone, sessionKey, sources} from "./workspace-agents-reads.js";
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
/** How the server knows the name of a computer. It says so, or nobody knows: a verified link to a computer proves nothing about its name. */
const nameProofs = {verified: "verified", reported: "reported"};

function computerFact(agent, computer) {
  if (!agent.machine_id || !computer) return ["Computer", "No verified computer", "unknown"];
  return ["Computer", computer.label, Object.hasOwn(nameProofs, computer.name_source) ? nameProofs[computer.name_source] : "unknown"];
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

function workRow(work, panel) {
  const {ports} = panel.page;
  const open = {ticket: ports.openTicket, triage: ports.openTriage}[work.kind], key = `work:${work.kind}:${scopedKey(work.project_id, work.id)}`;
  const lines = [el("span", {className: "key", text: work.key}), el("span", {className: "title", text: work.title}),
    el("span", {className: "small work-facts"}, el("span", {text: [roles[work.role] ?? words(work.role), words(work.state)].filter(Boolean).join(" · ")}), timeMark(work.since))];
  const row = open ? el("button", {className: "work-row", attrs: {type: "button"}, data: {key}, on: {click: () => open(work.project_id, work.id)}}, ...lines) : el("div", {className: "work-row"}, ...lines);
  return el("li", {data: {item: key}}, row, sessionActions(panel, work));
}

export class SessionPanel {
  agent = null;
  notes = null;
  texts = new Map();
  /** Whether the session still stands in the list. Silence never ends one, so an open session stays open without it. */
  isListed = true;
  #folds = new Set();
  #lanes = new Map();
  #reported = 0;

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
    this.notes = new PagedList(this.page.app, () => sources.received(project, id), {isOver: isGone, onDenied: error => this.page.denied(error, project), needs: () => this.#openNotes()});
  }

  /** Opens a session. Its work is known already, so it shows before the notes are read. */
  open(agent) {
    this.#reset(agent);
    showDetail(agent.label);
    this.draw(false);
    document.getElementById("detail").scrollTop = 0;
    return this.read().catch(error => this.page.failed(error));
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
    try { await notes?.read(); } finally { this.#settled(notes); }
  }

  moreNotes() {
    const {notes} = this;
    void notes.more().catch(() => {}).finally(() => this.#settled(notes));
    this.draw();
  }

  /** After each read of the notes. One that went away takes its text, its running read and its open state with it, so that it comes back closed and opens with one press. */
  #settled(notes) {
    if (!notes || this.notes !== notes) return;
    if (notes.error && isGone(notes.error)) return void this.page.sessionGone();
    this.#reportPanel(notes);
    const left = new Set(notes.rows.map(row => row.id));
    for (const id of new Set([...this.texts.keys(), ...this.#openNotes()])) if (!left.has(id)) this.#forgetNote(id);
    for (const id of this.#openNotes()) if (!notes.error && this.#lacksText(id)) void this.readText(id);
    this.draw();
  }

  /** Only the reader knows whether it finished here or followed an open delivery onto another page. */
  #reportPanel(notes) {
    if (!notes.next || notes.error || notes.isLoading || notes.number === this.#reported) return;
    this.#reported = notes.number;
    this.page.ports.receivedShown?.({project_id: this.agent.project_id, session_id: this.agent.id,
      first_delivery_id: notes.rows[0].id, next_cursor: notes.next});
  }

  /** Whether an open note still needs its text: nobody asked for it, or the last read failed for now. A text that is gone is not asked for again and again. */
  #lacksText(id) {
    const read = this.texts.get(id);
    return !read || Boolean(read.error && !read.isTrying && !isGone(read.error));
  }

  #openNotes() { return [...this.#folds].filter(key => key.startsWith("note:")).map(key => key.slice(5)); }

  #forgetNote(id) {
    this.#lanes.get(id)?.abort();
    this.#lanes.delete(id);
    this.texts.delete(id);
    this.#folds.delete(`note:${id}`);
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
    texts.set(id, {error: texts.get(id)?.error, isTrying: true}); // What failed stands there until the text comes.
    this.draw();
    try {
      const text = await app.run(lane, signal => answered(signal, () => app.reader.text(path, signal)));
      if (texts.has(id)) texts.set(id, {text});
    } catch (error) {
      if (isDenied(error)) return void this.page.denied(error, agent.project_id);
      if (interrupted(error)) return;
      if (texts.has(id)) texts.set(id, {error});
      if (this.texts === texts && isGone(error)) void this.read().catch(() => {}); // The list can still have a note that is gone.
    }
    if (this.texts === texts) this.draw();
  }

  /** The name in the head follows the session, and the focus stays on it. */
  draw(isPassive = true) {
    const {agent} = this;
    if (agent && ui.detailHeading.textContent !== agent.label) ui.detailHeading.textContent = agent.label;
    if (agent) redraw(ui.detailBody, this.#nodes(), {isPassive, announce: text => this.page.app.notify(text)});
  }

  canChange(project) {
    return this.agent?.project_id === project && this.page.app.state.projects.some(row => row.id === project && !row.archived);
  }

  /** The app has a composer of its own. In a browser the one that this browser may use opens here. */
  #sendButton(composer) {
    const {agent, page: {ports}} = this;
    if (!ports.sendNote && this.canChange(agent.project_id) && this.isListed && isCurrent(agent) && ownerAllowed(this.page.app, agent.project_id)) {
      return button("Send note", () => {
        if (this.agent?.id === agent.id && this.canChange(agent.project_id)) sendToSession(this, null);
      }, {data: {key: "session:send"}});
    }
    if (!this.canChange(agent.project_id) || !isCurrent(agent) || !(ports.sendNote || composer)) return null;
    const press = () => {
      if (this.agent?.id !== agent.id || !this.canChange(agent.project_id)) return;
      return ports.sendNote ? ports.sendNote({project: agent.project_id, session: agent.id, ticket: null}) : this.#compose();
    };
    return button("Send note", press, {data: {key: "session:send"}, attrs: {"aria-expanded": ports.sendNote ? null : String(this.isOpen("compose"))}});
  }

  #compose() {
    this.toggle("compose");
    if (this.isOpen("compose")) ui.detailBody.querySelector("textarea")?.focus();
  }

  #nodes() {
    const {agent, page} = this, {ports} = page, work = workOf(agent);
    const composer = ports.sendNote || !this.canChange(agent.project_id) ? null : ports.composer?.(agent);
    return [
      el("div", {className: "session-head", data: {item: "part:head"}}, el("span", {className: "session-state"}, mark(stateOf(agent)), el("span", {className: "small", text: providerLabel(agent.provider)}), contactMark(agent.last_contact)), this.#sendButton(composer)),
      this.isListed ? null : note("This session is not in the list any more. What you see here is the last known state.", "part-note"),
      composer && this.isOpen("compose") ? el("div", {data: {item: "part:composer"}}, composer) : null,
      el("section", {className: "panel-part", data: {item: "part:work"}}, el("div", {className: "group-head"}, el("h3", {text: "Current work", attrs: {tabindex: -1}}),
        work.length && ports.openWork ? button("Show in Tickets", () => ports.openWork(agent.project_id, agent.id), {className: "link", data: {key: "work:list"}}) : null),
      work.length ? el("ul", {className: "sheet"}, ...work.map(item => workRow(item, this))) : note("No current work.", "part-note")),
      receivedNodes(this),
      fold({key: "session:details", level: 3, className: "panel-part", name: el("span", {text: "Details"}), isOpen: this.isOpen("session:details"), onToggle: () => this.toggle("session:details"), content: () => this.#details()}),
    ];
  }

  /** The computer that can be changed now: the verified one that stands under Details, as long as all that was read agrees on it. */
  #changeable() {
    const {page} = this, now = page.lookUp(this.key), machine = this.agent.machine_id;
    if (!page.ports.changeComputer || !this.canChange(this.agent.project_id) || !machine || !now?.isCertain || !isCurrent(now.agent) || now.agent.machine_id !== machine || !page.computerOf(now.agent)) return null;
    return {project: now.agent.project_id, machine, session: now.agent.id};
  }

  /** `shown` is the computer that stood beside the button. When it is not the one of this session any more, nothing is asked. */
  #changeComputer(kind, shown) {
    const target = this.agent && this.#changeable();
    if (target?.project === shown.project && target.machine === shown.machine && target.session === shown.session) return void this.page.ports.changeComputer(kind, target);
    this.page.app.notify("The computer of this session changed. Look at it again before you change it.");
    this.page.settle();
  }

  #details() {
    const {agent, page} = this, computer = page.computerOf(agent), target = this.#changeable();
    const known = knownFacts(agent, computer).map(([name, value, proof]) => el("div", {}, el("dt", {text: name}), value && el("dd", {text: value}), el("dd", {className: "proof"}, mark(proofs[proof]))));
    const isDoubted = !target && this.canChange(agent.project_id) && page.ports.changeComputer && agent.machine_id && computer && this.isListed;
    return [el("dl", {className: "proofs"}, ...known), grantControl(this, computer), target ? el("div", {className: "computer-changes"}, ...computerChanges.map(([kind, text]) =>
      button(text, () => this.#changeComputer(kind, target), {className: kind === "revoke" ? "danger" : "", data: {key: `computer:${kind}:${scopedKey(target.project, target.machine)}`}})))
      : isDoubted && note("This computer is not confirmed right now. Refresh to check it again before you change it.", "part-note")];
  }
}
