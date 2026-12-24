import {receivedView} from "./agents-view.js";
import {sections, ticketDetail} from "./detail-view.js";
import {note, replace} from "./dom.js";
import {mediaSummary, missingRequestNotices, requestDetail} from "./inbox-view.js";
import {announce, showDetail, showList, ui} from "./layout.js";
import {Lane, failureText, interrupted, settledFailure} from "./loader.js";
import {ReadRefused} from "./read.js";
import {paths, scopedKey} from "./routes.js";
import {composer, requestArgs, requestLeftInbox} from "./write-view.js";

const placeholder = "Select a ticket, request or agent to see its details.";

function emptyPage() {
  return {rows: [], next: null, status: "loading", error: null};
}

/** The detail pane: one ticket, request or agent session at a time. */
export class DetailPane {
  lane = new Lane();
  lanes = new Map();
  view = null;
  open = new Set();
  sections = new Map();
  data = null;
  message = null;
  received = null;
  request = null;
  missing = null;

  constructor(app) {
    this.app = app;
  }

  abort() {
    for (const lane of this.lanes.values()) lane.abort();
    this.lane.abort();
  }

  #reset() {
    this.abort();
    this.lanes.clear();
    this.open = new Set();
    this.sections = new Map();
    this.data = this.message = this.received = this.request = this.missing = null;
  }

  /** Paths displayed now; passive refresh re-reads these. */
  paths() {
    const view = this.view;
    if (!view) return [];
    if (view.kind === "session") return [paths.received(view.project, view.id, null)];
    if (view.kind === "request") return view.row.kind === "media" ? [] : [paths.request(view.project, view.id)];
    return [paths.ticket(view.project, view.id), ...[...this.open].map(id => this.#sectionPath(id, null))];
  }

  #sectionPath(id, cursor) {
    const {project, id: ticket} = this.view;
    return id === "history" ? paths.history(project, ticket, cursor) : paths.section(project, ticket, id, cursor);
  }

  /** Open a selection. `view` is {kind, project, id, title, row}; `trigger` is the row's key. */
  show(view, trigger) {
    this.#reset();
    this.view = view;
    this.trigger = trigger;
    this.app.state.selected = `${view.kind}:${scopedKey(view.project, view.id)}`;
    replace(ui.detailBody, [note("Loading…", "hint")], {passive: false});
    showDetail(view.title);
    return this.load("enter");
  }

  close() {
    this.#reset();
    this.view = null;
    this.app.state.selected = null;
    ui.detailHeading.textContent = "Details";
    ui.detailBody.replaceChildren(note(placeholder, "hint"));
    showList(this.trigger);
  }

  /** Forget the selection without moving focus, for example after navigation. */
  clear() {
    this.#reset();
    this.view = null;
    ui.detailHeading.textContent = "Details";
    ui.detailBody.replaceChildren(note(placeholder, "hint"));
  }

  /**
   * Read and render the selection. Resolves true when the pane shows a current result or a definite
   * refusal and false after a temporary failure; passive refreshes throw on temporary failures instead.
   * A request that no longer exists is settled: the pane keeps this page's unconfirmed actions for it.
   */
  async load(mode) {
    const view = this.view;
    if (!view) return true;
    if (view.kind === "request" && view.row.kind === "media") {
      this.#render(mediaSummary(view.row, this.app, this.app.media(view.project)), mode);
      return true;
    }
    const read = {ticket: s => this.#ticket(s, mode), request: s => this.#request(s), session: s => this.#session(s)}[view.kind];
    try {
      const nodes = await this.app.run(this.lane, read);
      if (this.view === view) this.#renderLoaded(view, nodes, mode);
      return true;
    } catch (error) {
      if (interrupted(error)) throw error;
      if (this.#missingRequest(view, error)) {
        this.#render(this.#missingNodes(), mode);
        return true;
      }
      if (mode === "passive" && !settledFailure(error)) throw error;
      this.#render([note(failureText(error), "warning")], mode);
      return settledFailure(error) ? true : error;
    }
  }

  #renderLoaded(view, nodes, mode) {
    if (mode === "passive" && this.request && requestLeftInbox(this.app, view, this.request.summary.status)) {
      this.close(); this.app.main.render("passive"); return;
    }
    this.#render(nodes, mode);
  }

  #render(nodes, mode) {
    replace(ui.detailBody, nodes, {passive: mode === "passive", announce});
  }

  async #ticket(signal, mode) {
    const {project, id} = this.view;
    const result = await this.app.reader.json(paths.ticket(project, id), "decodeTicketDetail", {project_id: project, parent_id: id}, signal);
    this.data = result.data.item;
    const failure = mode === "passive" ? await this.#refreshOpenSections(signal) : null;
    const nodes = this.#ticketNodes();
    if (failure) {
      this.#render(nodes, mode);
      throw failure;
    }
    return nodes;
  }

  async #refreshOpenSections(signal) {
    let failure = null;
    for (const section of this.open) {
      try {
        await this.#readSection(section, false, signal);
      } catch (error) {
        if (interrupted(error)) throw error;
        if (!settledFailure(error)) failure ??= error;
        this.sections.set(section, {...(this.sections.get(section) ?? emptyPage()), status: "error", error: failureText(error)});
      }
    }
    return failure;
  }

  #ticketNodes() {
    return ticketDetail(this.data, {
      open: this.open,
      state: this.sections,
      facetName: (kind, id) => this.app.facetName(kind, this.view.project, id),
      media: this.app.media(this.view.project),
      onSection: id => this.toggleSection(id),
      onMore: id => this.loadSection(id, true),
      composer: () => this.#noteComposer(),
    });
  }

  async #readSection(id, more, signal) {
    const section = sections.find(item => item.id === id);
    const current = this.sections.get(id) ?? emptyPage();
    const result = await this.app.reader.page(cursor => this.#sectionPath(id, cursor), more ? current.next : null,
      section.decoder, {project_id: this.view.project, parent_id: this.view.id}, signal);
    const rows = more && !result.reset ? [...current.rows, ...result.data.rows] : result.data.rows;
    this.sections.set(id, {rows, next: result.data.has_more ? result.data.next_cursor : null, status: "ready", error: null});
  }

  toggleSection(id) {
    if (this.open.has(id)) {
      this.open.delete(id);
      this.lanes.get(id)?.abort();
      this.sections.delete(id);
      return this.#render(this.#ticketNodes(), "passive");
    }
    this.open.add(id);
    return this.loadSection(id, false);
  }

  /** Load the first page (or the next page) of one ticket section. */
  async loadSection(id, more) {
    const view = this.view;
    const lane = this.lanes.get(id) ?? new Lane();
    this.lanes.set(id, lane);
    this.sections.set(id, {...(this.sections.get(id) ?? emptyPage()), status: "loading"});
    this.#render(this.#ticketNodes(), "passive");
    try {
      await this.app.run(lane, signal => this.#readSection(id, more, signal));
    } catch (error) {
      if (interrupted(error)) return;
      this.sections.set(id, {...this.sections.get(id), status: "error", error: failureText(error)});
    }
    if (this.view === view) this.#render(this.#ticketNodes(), "passive");
  }

  async #request(signal) {
    const {project, id} = this.view;
    const result = await this.app.reader.json(paths.request(project, id), "decodeRequestDetail", {project_id: project, parent_id: id}, signal);
    this.request = result.data.item;
    this.missing = null;
    return requestDetail(this.request, this.#requestContext());
  }

  /** Record a request detail that answers 404 as settled; true when `error` is that refusal. */
  #missingRequest(view, error) {
    if (view.kind !== "request" || !(error instanceof ReadRefused) || error.status !== 404 || this.view !== view) return false;
    this.request = null;
    this.missing = failureText(error);
    return true;
  }

  #missingNodes() {
    const writes = this.app.writes;
    const ctx = {writes, render: () => this.#repaint(), retry: formKey => this.#commit(formKey, render => writes.retry(formKey, render))};
    return [note(this.missing, "warning"), ...missingRequestNotices(this.view.project, this.view.id, ctx)];
  }

  /** Repaint the current selection from page memory after a form change. */
  #repaint() {
    const kind = this.view?.kind;
    if (kind === "ticket" && this.data) this.#render(this.#ticketNodes(), "passive");
    if (kind === "request" && this.request) this.#render(requestDetail(this.request, this.#requestContext()), "passive");
    else if (kind === "request" && this.missing) this.#render(this.#missingNodes(), "passive");
    if (kind === "session") this.#render(this.#sessionNodes(), "passive");
  }

  /** Submit one owner command for the open selection, announce its outcome and re-read what it changed. */
  #write(key, method, args) {
    return this.#commit(key, render => this.app.writes.submit(key, method, this.view.project, args, render));
  }

  /** Run `send(render)` for form `key`, announce its outcome and re-read what a confirmed write changed. */
  async #commit(key, send) {
    const view = this.view;
    const writes = this.app.writes;
    const receipt = await send(() => { if (this.view === view) this.#repaint(); });
    const message = writes.form(key).message;
    if (message) this.app.notify(message);
    if (receipt && this.view === view) {
      const left = requestLeftInbox(this.app, view, receipt.result?.state, Boolean(receipt.result?.owner_snoozed));
      if (left) this.close();
      const reads = [left ? null : this.load("passive"), view.kind === "request" ? this.app.main.load("passive") : null];
      await Promise.allSettled(reads.filter(Boolean));
    }
    return receipt;
  }

  #requestContext() {
    const summary = this.request.summary;
    const key = `request:${summary.project_id}:${summary.id}`;
    return {
      projectName: id => this.app.projectName(id),
      writes: this.app.writes,
      can: action => this.app.writes.allowed(summary.project_id, action),
      render: () => this.#repaint(),
      retry: formKey => this.#commit(formKey, render => this.app.writes.retry(formKey, render)),
      answer: args => this.#write(`${key}:answer`, "human_request_answer", args),
      snooze: snoozed => this.#write(`${key}:manage`, "human_request_snooze", requestArgs(summary, {snoozed})),
      cancel: reason => this.#write(`${key}:manage`, "human_request_cancel", requestArgs(summary, reason ? {reason} : {})),
    };
  }

  #noteComposer() {
    const {project, id} = this.view;
    if (!this.app.writes.allowed(project, "message_send")) return null;
    const key = `note:${scopedKey(project, id)}`;
    return composer({key, label: "Owner note", action: "Post note", writes: this.app.writes, render: () => this.#repaint(),
      send: body => this.#write(key, "message_send", {task_id: id, body})});
  }

  #messageComposer() {
    const {project, id} = this.view;
    if (!this.app.writes.allowed(project, "message_send")) return null;
    const key = `message:${scopedKey(project, id)}`;
    return composer({key, label: "Message to this agent", action: "Send message", writes: this.app.writes,
      render: () => this.#repaint(),
      send: body => this.#write(key, "message_send", {recipient: {kind: "session", session_id: id}, body})});
  }

  async #session(signal) {
    const {project, id} = this.view;
    const result = await this.app.reader.page(cursor => paths.received(project, id, cursor), null, "decodeAgentReceived",
      {project_id: project, parent_id: id}, signal);
    this.received = {rows: result.data.rows, next: result.data.has_more ? result.data.next_cursor : null, status: "ready"};
    return this.#sessionNodes();
  }

  #sessionNodes() {
    return receivedView(this.view.row, this.received ?? emptyPage(), {
      projectName: id => this.app.projectName(id),
      message: this.message,
      composer: this.#messageComposer(),
      onMessage: row => this.openMessage(row),
      onCloseMessage: () => this.closeMessage(),
      onMore: () => this.moreReceived(),
    });
  }

  async moreReceived() {
    const {project, id} = this.view;
    const view = this.view;
    try {
      const result = await this.app.run(this.lane, signal => this.app.reader.page(cursor => paths.received(project, id, cursor),
        this.received.next, "decodeAgentReceived", {project_id: project, parent_id: id}, signal));
      const rows = result.reset ? result.data.rows : [...this.received.rows, ...result.data.rows];
      this.received = {rows, next: result.data.has_more ? result.data.next_cursor : null, status: "ready"};
    } catch (error) {
      if (interrupted(error)) return;
      this.received = {...this.received, error: failureText(error)};
    }
    if (this.view === view) this.#render(this.#sessionNodes(), "passive");
  }

  /** Show one exact authorized message as plain text. */
  async openMessage(row) {
    const {project, id} = this.view;
    const view = this.view;
    this.message = {text: null};
    this.#render(this.#sessionNodes(), "passive");
    const lane = this.lanes.get("message") ?? new Lane();
    this.lanes.set("message", lane);
    try {
      this.message = {text: await this.app.run(lane, signal => this.app.reader.text(paths.message(project, id, row.message_id), signal))};
    } catch (error) {
      if (interrupted(error)) return;
      this.message = {error: failureText(error)};
    }
    if (this.view !== view) return;
    this.#render(this.#sessionNodes(), "passive");
    ui.detailBody.querySelector("[data-key='message:full']")?.focus();
  }

  closeMessage() {
    this.message = null;
    this.#render(this.#sessionNodes(), "passive");
    ui.detailBody.querySelector("[data-key='more:received'], .records button")?.focus();
  }
}
