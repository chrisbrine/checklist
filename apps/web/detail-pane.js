import {receivedView} from "./agents-view.js";
import {DetailActions} from "./detail-actions.js";
import {BackStack, TicketDependencyTracker, handleTicketKeydown, handleTicketOutsideClick} from "./detail-links.js";
import {DetailSegmentState} from "./detail-segments.js";
import {TextFileInspector, buildTicketPaneContext, loadOptionalTicketReads, sections, ticketDetail} from "./detail-view.js";
import {button, note, replace} from "./dom.js";
import {mediaSummary, missingRequestNotices, requestDetail} from "./inbox-view.js";
import {announce, showDetail, showList, ui} from "./layout.js";
import {Lane, failureText, interrupted, settledFailure} from "./loader.js";
import {nextStepRefreshAt} from "./next-step.js";
import {ReadRefused} from "./read.js";
import {stripBidi} from "./rich-text.js";
import {paths, scopedKey} from "./routes.js";
import {TicketHost} from "./ticket-intents.js";
import {ticketReads} from "./ticket-routes.js";
import {requestLeftInbox} from "./write-view.js";

const placeholder = "Select a ticket, request or agent to see its details.";
const emptyPage = () => ({rows: [], next: null, status: "loading", error: null});

/** The detail pane: one ticket, request or agent session at a time, with 16-record Back stack and live dependency tracking. */
export class DetailPane {
  lane = new Lane(); lanes = new Map(); view = null; open = new Set(); sections = new Map();
  history = new BackStack(); deps = new TicketDependencyTracker(); segmentState = new DetailSegmentState();
  textInspector = new TextFileInspector(); data = null; message = null; received = null; request = null; missing = null;
  extras = {requests: null, earlierFiles: null, submission: null, handles: null};
  flags = {meta: false, briefSource: false, earlier: false, menu: false};
  #quietTimer = null;

  constructor(app) {
    this.app = app;
    this.actions = new DetailActions(this, () => this.repaint());
    this.host = new TicketHost();
    if (this.host.place?.segment) this.segmentState.restore("ticket", this.host.place.segment);
    globalThis.document?.addEventListener?.("keydown", event => handleTicketKeydown(this, event));
    ui.main?.addEventListener?.("click", event => handleTicketOutsideClick(this, event));
  }

  get canBack() { return this.history.canBack; }
  touches(batch) { return this.view?.kind === "ticket" && this.deps.touches(batch); }
  handleKeydown(event) { handleTicketKeydown(this, event); }
  handleOutsideClick(event) { handleTicketOutsideClick(this, event); }

  abort() {
    clearTimeout(this.#quietTimer); this.#quietTimer = null;
    for (const lane of this.lanes.values()) lane.abort();
    this.lane.abort();
  }

  #reset() {
    this.abort(); this.textInspector.teardown(); this.lanes.clear(); this.open = new Set(); this.sections = new Map(); this.deps.clear();
    this.data = this.message = this.received = this.request = this.missing = null;
    this.extras = {requests: null, earlierFiles: null, submission: null, handles: null};
    this.flags = {meta: false, briefSource: false, earlier: false, menu: false};
  }

  paths() {
    const v = this.view;
    if (!v || v.kind === "round") return [];
    if (v.kind === "item") return [this.app.rounds.details.itemPath(v)];
    if (v.kind === "session") return [paths.received(v.project, v.id, null)];
    if (v.kind === "request") return v.row.kind === "media" ? [] : [paths.request(v.project, v.id)];
    return [paths.ticket(v.project, v.id), paths.section(v.project, v.id, "relations", null), ...[...this.open].map(id => this.#sectionPath(id, null))];
  }

  #sectionPath(id, cursor) {
    const {project, id: ticket} = this.view;
    if (id === "history") return paths.history(project, ticket, cursor);
    return id === "attachments" ? ticketReads.attachmentsMore(project, ticket, cursor) : paths.section(project, ticket, id, cursor);
  }

  show(view, trigger, {pushHistory = false} = {}) {
    if (pushHistory && this.view) this.history.push({view: this.view, trigger: this.trigger});
    else if (!pushHistory) this.history.clear();
    this.#reset();
    this.view = view; this.trigger = trigger;
    if (view.kind === "ticket") this.deps.reset(view.project, view.id);
    this.app.state.selected = `${view.kind}:${scopedKey(view.project, view.id)}`;
    replace(ui.detailBody, [note("Loading…", "hint")], {passive: false});
    showDetail(stripBidi(view.title));
    return this.load("enter");
  }

  back() {
    const prev = this.history.pop();
    return prev ? this.show(prev.view, prev.trigger, {pushHistory: false}) : (this.close(), null);
  }

  openRelated(ref) {
    if (!ref?.id || !ref?.project_id) return null;
    return this.show({kind: "ticket", project: ref.project_id, id: ref.id, title: ref.title || ref.key || "Ticket", row: ref}, this.trigger, {pushHistory: true});
  }

  close() {
    if (this.view?.kind === "ticket" && this.host.can("deselect")) {
      void this.host.ask("deselect", {project_id: this.view.project}).catch(() => {});
    }
    this.clear(); this.app.state.selected = null; showList(this.trigger);
  }

  clear() {
    this.history.clear(); this.#reset(); this.view = null;
    ui.detailHeading.textContent = "Details";
    ui.detailBody.replaceChildren(note(placeholder, "hint"));
  }

  selectSegment(id) {
    if (!this.segmentState.select("ticket", id)) return;
    if (id === "files" && !this.sections.has("attachments")) { void this.loadSection("attachments", false); void this.#loadExtra("files"); }
    if (id === "notes" && !this.sections.has("history")) void this.loadSection("history", false);
    if (id === "work" && !this.extras.submission) void this.#loadExtra("work");
    this.repaint();
  }

  async #loadExtra(kind) {
    const view = this.view, lane = this.lanes.get(`extra:${kind}`) ?? new Lane();
    if (view?.kind !== "ticket") return;
    this.lanes.set(`extra:${kind}`, lane);
    try { await this.app.run(lane, signal => loadOptionalTicketReads(this, kind, signal)); }
    catch (error) { if (interrupted(error)) return; }
    if (this.view === view) this.repaint();
  }

  #handleLoadError(view, error, mode) {
    if (this.#missingRequest(view, error)) { this.#render(this.#missingNodes(), mode); return true; }
    if (view.kind === "ticket" && error instanceof ReadRefused && error.status === 404) {
      this.#render([note("This ticket was permanently removed.", "warning"), button("Close", () => this.close(), {data: {key: "detail:close-missing"}})], mode);
      return true;
    }
    if (mode === "passive" && !settledFailure(error)) throw error;
    this.#render([note(failureText(error), "warning")], mode);
    return settledFailure(error) ? true : error;
  }

  async load(mode) {
    const view = this.view;
    if (!view) return true;
    if (view.kind === "request" && view.row.kind === "media") { this.#render(mediaSummary(view.row, this.app, this.app.media(view.project)), mode); return true; }
    const read = {ticket: s => this.#ticket(s, mode), request: s => this.#request(s), session: s => this.#session(s),
      item: s => this.app.rounds.details.itemPane(s, view), round: async () => this.app.rounds.details.roundPane()}[view.kind];
    try {
      const made = await this.app.run(this.lane, read), nodes = typeof made === "function" ? made() : made;
      if (this.view === view) this.#renderLoaded(view, nodes, mode);
      return true;
    } catch (error) {
      if (interrupted(error)) throw error;
      return this.#handleLoadError(view, error, mode);
    }
  }

  #renderLoaded(view, nodes, mode) {
    if (mode === "passive" && this.request && requestLeftInbox(this.app, view, this.request.summary.status)) { this.close(); this.app.main.render("passive"); return; }
    this.#render(nodes, mode);
  }

  #render(nodes, mode) { replace(ui.detailBody, nodes, {passive: mode === "passive", announce}); }

  #scheduleQuietCheck() {
    clearTimeout(this.#quietTimer);
    const at = nextStepRefreshAt(this.data?.step);
    if (!at) return;
    this.#quietTimer = setTimeout(() => { if (this.view?.kind === "ticket" && this.data) this.repaint(); }, Math.max(250, Math.min(2_147_483_647, at - Date.now() + 50)));
    this.#quietTimer.unref?.();
  }

  async #ticket(signal, mode) {
    const {project, id} = this.view;
    this.data = (await this.app.reader.json(paths.ticket(project, id), "decodeTicketDetail", {project_id: project, parent_id: id}, signal)).data.item;
    ui.detailHeading.textContent = stripBidi(this.data.summary.title);
    this.deps.updateDetail(this.data);
    if (this.host.can("ticket_selection")) {
      void this.host.ask("ticket_selection", {project_id: project, task_id: id, revision: String(this.data.summary.revision)}).catch(() => {});
    }
    this.#scheduleQuietCheck();
    try {
      await this.#readSection("relations", false, signal);
      const rel = this.sections.get("relations");
      this.deps.updateRelations(rel?.rows ?? [], Boolean(rel?.next));
    } catch (error) { if (interrupted(error)) throw error; this.deps.updateRelations([], false); }
    await loadOptionalTicketReads(this, "ticket", signal);
    const failure = mode === "passive" ? await this.#refreshOpenSections(signal) : null;
    const nodes = this.#ticketNodes();
    if (failure) { this.#render(nodes, mode); throw failure; }
    return nodes;
  }

  async #refreshOpenSections(signal) {
    let failure = null;
    for (const section of this.open) {
      try { await this.#readSection(section, false, signal); }
      catch (error) {
        if (interrupted(error)) throw error;
        if (!settledFailure(error)) failure ??= error;
        this.sections.set(section, {...(this.sections.get(section) ?? emptyPage()), status: "error", error: failureText(error)});
      }
    }
    return failure;
  }

  #ticketNodes() { return ticketDetail(this.data, buildTicketPaneContext(this, () => this.repaint(), announce)); }

  async #readSection(id, more, signal) {
    const section = sections.find(item => item.id === id), current = this.sections.get(id) ?? emptyPage();
    const result = await this.app.reader.page(cursor => this.#sectionPath(id, cursor), more ? current.next : null,
      section.decoder, {project_id: this.view.project, parent_id: this.view.id}, signal);
    const rows = more && !result.reset ? [...current.rows, ...result.data.rows] : result.data.rows;
    this.sections.set(id, {rows, next: result.data.has_more ? result.data.next_cursor : null, status: "ready", error: null});
  }

  toggleSection(id) {
    if (this.open.has(id)) { this.open.delete(id); this.lanes.get(id)?.abort(); this.sections.delete(id); return this.#render(this.#ticketNodes(), "passive"); }
    this.open.add(id);
    return this.loadSection(id, false);
  }

  async loadSection(id, more) {
    const view = this.view, lane = this.lanes.get(id) ?? new Lane();
    this.lanes.set(id, lane);
    this.sections.set(id, {...(this.sections.get(id) ?? emptyPage()), status: "loading"});
    this.#render(this.#ticketNodes(), "passive");
    try {
      await this.app.run(lane, signal => this.#readSection(id, more, signal));
      if (id === "relations") { const rel = this.sections.get("relations"); this.deps.updateRelations(rel?.rows ?? [], Boolean(rel?.next)); }
    } catch (error) {
      if (interrupted(error)) return;
      this.sections.set(id, {...this.sections.get(id), status: "error", error: failureText(error)});
    }
    if (this.view === view) this.#render(this.#ticketNodes(), "passive");
  }

  async #request(signal) {
    const {project, id} = this.view;
    this.request = (await this.app.reader.json(paths.request(project, id), "decodeRequestDetail", {project_id: project, parent_id: id}, signal)).data.item;
    this.missing = null;
    return requestDetail(this.request, this.actions.requestContext());
  }

  #missingRequest(view, error) {
    if (view.kind !== "request" || !(error instanceof ReadRefused) || error.status !== 404 || this.view !== view) return false;
    this.request = null; this.missing = failureText(error); return true;
  }

  #missingNodes() { return [note(this.missing, "warning"), ...missingRequestNotices(this.view.project, this.view.id, this.actions.formContext())]; }

  repaint() {
    const kind = this.view?.kind;
    if (kind === "ticket" && this.data) this.#render(this.#ticketNodes(), "passive");
    if (kind === "request" && this.request) this.#render(requestDetail(this.request, this.actions.requestContext()), "passive");
    else if (kind === "request" && this.missing) this.#render(this.#missingNodes(), "passive");
    if (kind === "session") this.#render(this.#sessionNodes(), "passive");
  }

  async #session(signal) {
    const {project, id} = this.view;
    const result = await this.app.reader.page(cursor => paths.received(project, id, cursor), null, "decodeAgentReceived", {project_id: project, parent_id: id}, signal);
    this.received = {rows: result.data.rows, next: result.data.has_more ? result.data.next_cursor : null, status: "ready"};
    return this.#sessionNodes();
  }

  #sessionNodes() {
    return receivedView(this.view.row, this.received ?? emptyPage(), {
      projectName: id => this.app.projectName(id), message: this.message, composer: this.actions.messageComposer(),
      onMessage: row => this.openMessage(row), onCloseMessage: () => this.closeMessage(), onMore: () => this.moreReceived(),
    });
  }

  async moreReceived() {
    const {project, id} = this.view, view = this.view;
    try {
      const result = await this.app.run(this.lane, signal => this.app.reader.page(cursor => paths.received(project, id, cursor),
        this.received.next, "decodeAgentReceived", {project_id: project, parent_id: id}, signal));
      this.received = {rows: result.reset ? result.data.rows : [...this.received.rows, ...result.data.rows], next: result.data.has_more ? result.data.next_cursor : null, status: "ready"};
    } catch (error) { if (interrupted(error)) return; this.received = {...this.received, error: failureText(error)}; }
    if (this.view === view) this.#render(this.#sessionNodes(), "passive");
  }

  async openMessage(row) {
    const {project, id} = this.view, view = this.view, lane = this.lanes.get("message") ?? new Lane();
    this.message = {text: null}; this.#render(this.#sessionNodes(), "passive"); this.lanes.set("message", lane);
    try { this.message = {text: await this.app.run(lane, signal => this.app.reader.text(paths.message(project, id, row.message_id), signal))}; }
    catch (error) { if (interrupted(error)) return; this.message = {error: failureText(error)}; }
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
