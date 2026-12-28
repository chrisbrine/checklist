import {receivedView} from "./agents-view.js";
import {DetailActions} from "./detail-actions.js";
import {BackStack, TicketDependencyTracker, handleTicketKeydown, handleTicketOutsideClick} from "./detail-links.js";
import {NotesPanelState, bindNotesContext} from "./detail-notes.js";
import {DetailSegmentState} from "./detail-segments.js";
import {TextFileInspector, buildTicketPaneContext, loadOptionalTicketReads, loadWorkSubmissions, sections, ticketDetail} from "./detail-view.js";
import {button, note, replace} from "./dom.js";
import {groupFor} from "./group-pane.js";
import {panelPaths, refreshHandles} from "./ticket-panels.js";
import {mediaSummary} from "./inbox-media.js";
import {announce, showDetail, showList, ui} from "./layout.js";
import {Lane, failureText, interrupted, settledFailure} from "./loader.js";
import {openEmbeddedMedia} from "./media-view.js";
import {nextStepRefreshAt} from "./next-step.js";
import {ReadRefused} from "./read.js";
import {stripBidi} from "./rich-text.js";
import {paths, scopedKey} from "./routes.js";
import {TicketHost} from "./ticket-intents.js";
import {ticketReads} from "./ticket-routes.js";

const sameRecord = (current, view) => current?.project === view.project && current.kind === view.kind && current.id === view.id;
const placeholder = "Select a ticket, request or agent to see its details.";
const emptyPage = () => ({rows: [], next: null, status: "loading", error: null});

/** The detail pane: one ticket, request or agent session at a time, with 16-record Back stack and live dependency tracking. */
export class DetailPane {
  lane = new Lane(); lanes = new Map(); view = null; open = new Set(); openSources = new Set(); sections = new Map();
  history = new BackStack(); deps = new TicketDependencyTracker(); segmentState = new DetailSegmentState();
  textInspector = new TextFileInspector(); notesState = new NotesPanelState(); data = null; message = null; received = null;
  extras = {requests: null, earlierFiles: null, submissions: null, submission: null, selectedSubmissionId: null, handles: null};
  flags = {meta: false, briefSource: false, earlier: false, menu: false, submissionLoading: false};
  #quietTimer = null;
  #selectionPending = false;

  constructor(app) {
    this.app = app;
    this.actions = new DetailActions(this, () => this.repaint());
    this.host = new TicketHost();
    const place = this.host.place;
    if (place?.segment) this.segmentState.restore(place.open?.kind ?? "ticket", place.segment);
    globalThis.document?.addEventListener?.("keydown", event => handleTicketKeydown(this, event));
    ui.main?.addEventListener?.("click", event => handleTicketOutsideClick(this, event));
  }

  get canBack() { return this.history.canBack; }
  touches(batch) { return this.view?.kind === "ticket" && this.deps.touches(batch); }
  handleKeydown(event) { handleTicketKeydown(this, event); }
  handleOutsideClick(event) { handleTicketOutsideClick(this, event); }

  abort() { clearTimeout(this.#quietTimer); this.#quietTimer = null; for (const lane of this.lanes.values()) lane.abort(); this.lane.abort(); }

  #reset() {
    this.abort(); this.textInspector.teardown(); this.notesState.reset(); this.lanes.clear(); this.open = new Set(); this.openSources = new Set(); this.sections = new Map(); this.deps.clear();
    this.data = this.message = this.received = null;
    this.#selectionPending = false;
    this.extras = {requests: null, earlierFiles: null, submissions: null, submission: null, selectedSubmissionId: null, handles: null};
    this.flags = {meta: false, briefSource: false, earlier: false, menu: false, submissionLoading: false};
  }

  #activeSectionIds(includeOpen = true) {
    const ids = new Set(includeOpen ? this.open : []), seg = this.segmentState.activeFor("ticket");
    if (seg === "files") ids.add("attachments");
    if (seg === "notes") ids.add("history");
    return ids;
  }

  #workPaths(v) {
    if (this.segmentState.activeFor("ticket") !== "work") return [];
    const subId = this.extras.selectedSubmissionId ?? this.extras.submission?.summary?.id;
    return [ticketReads.submissions(v.project, v.id, null), ...(subId ? [ticketReads.submissionDetail(v.project, v.id, subId)] : [])];
  }

  paths() {
    const v = this.view;
    if (!v || v.kind === "round") return [];
    if (v.kind === "item") return [this.app.rounds.details.itemPath(v)];
    if (v.kind === "session") return [paths.received(v.project, v.id, null)];
    if (v.kind === "request") return [];
    const group = groupFor(this);
    if (group) return group.paths();
    if (this.data?.summary.trashed) return [paths.ticket(v.project, v.id)];
    return [paths.ticket(v.project, v.id), ...panelPaths(v, this.segmentState.activeFor("ticket")), paths.section(v.project, v.id, "relations", null),
      ...[...this.#activeSectionIds()].map(id => this.#sectionPath(id, null)), ...this.#workPaths(v)];
  }

  #sectionPath(id, cursor) {
    const {project, id: ticket} = this.view;
    return id === "history" ? paths.history(project, ticket, cursor) : id === "attachments" ? ticketReads.attachmentsMore(project, ticket, cursor) : paths.section(project, ticket, id, cursor);
  }

  show(view, trigger, {pushHistory = false, preserveHistory = false, defer = false} = {}) {
    if (!sameRecord(this.view, view)) this.host.deselect(this.view);
    if (pushHistory && this.view) this.history.push({view: this.view, trigger: this.trigger});
    else if (!pushHistory && !preserveHistory) this.history.clear();
    this.#reset(); this.view = view; this.trigger = trigger;
    if (view.kind === "ticket") this.deps.reset(view.project, view.id);
    this.app.state.selected = `${view.kind}:${scopedKey(view.project, view.id)}`;
    replace(ui.detailBody, [note("Loading…", "hint")], {passive: false});
    showDetail(stripBidi(view.title));
    if (!defer) return this.load("enter");
  }

  back() { const prev = this.history.pop(); return prev ? this.show(prev.view, prev.trigger, {preserveHistory: true}) : (this.close(), null); }
  openRelated(ref) { return ref?.id && ref?.project_id ? this.show({kind: "ticket", project: ref.project_id, id: ref.id, title: ref.title || ref.key || "Ticket", row: ref}, this.trigger, {pushHistory: true}) : null; }

  close() {
    this.clear(); this.app.state.selected = null; showList(this.trigger);
    this.app.main?.rememberWindow?.();
    this.app.main?.render?.("passive");
  }

  clear() { this.host.deselect(this.view); this.history.clear(); this.#reset(); this.view = null; ui.detailHeading.textContent = "Details"; ui.detailBody.replaceChildren(note(placeholder, "hint")); }

  selectSegment(id) {
    if (this.view?.kind === "triage") return groupFor(this).select(id);
    if (this.view?.kind !== "ticket" || this.data?.summary.trashed) return;
    if (!this.segmentState.select("ticket", id)) return;
    this.app.main?.rememberWindow?.();
    this.#ensureSegment(id);
    this.repaint();
  }

  #ensureSegment(id) {
    const missing = name => !this.sections.get(name) || this.sections.get(name).status === "error";
    if (id === "files") { if (missing("attachments")) void this.loadSection("attachments", false); if (!this.extras.earlierFiles) void this.#loadExtra("files"); }
    if (id === "notes" && missing("history")) void this.loadSection("history", false);
    if (id === "work" && (!this.extras.submissions || this.extras.submissions.status === "error")) void this.loadWork(false);
  }

  openEmbeddedMedia(ref, trigger) { return openEmbeddedMedia(this, ref, trigger, announce); }

  async loadWork(more = false) {
    const view = this.view, lane = this.lanes.get("extra:work") ?? new Lane();
    if (view?.kind !== "ticket") return;
    this.lanes.set("extra:work", lane);
    this.flags.submissionLoading = true;
    this.extras.submissions = {...(this.extras.submissions ?? emptyPage()), status: "loading", error: null};
    this.repaint();
    try {
      const fail = await this.app.run(lane, signal => loadWorkSubmissions(this, more, signal));
      if (fail) this.app.onFailed?.(fail);
    } catch (error) { if (interrupted(error)) return; }
    finally { if (this.view === view) this.flags.submissionLoading = false; }
    if (this.view === view) this.repaint();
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
    const read = this.#readerFor(view, mode);
    if (!read) return true;
    return this.#loadView(read, view, mode);
  }

  #readerFor(view, mode) {
    const group = groupFor(this);
    return group ? s => group.load(s) : {ticket: s => this.#ticket(s, mode), session: s => this.#session(s),
      item: s => this.app.rounds.details.itemPane(s, view), round: async () => this.app.rounds.details.roundPane()}[view.kind];
  }

  async #loadView(read, view, mode) {
    try {
      const made = await this.app.run(this.lane, read);
      if (this.view === view) {
        if (view.kind === "ticket") this.#renderTicket(mode);
        else this.#render(typeof made === "function" ? made() : made, mode);
        if (mode === "enter" && (groupFor(this) || view.kind === "ticket")) this.app.main?.rememberWindow?.();
      }
      return true;
    } catch (error) {
      if (interrupted(error)) throw error;
      return this.#handleLoadError(view, error, mode);
    }
  }

  #render(nodes, mode) { replace(ui.detailBody, nodes, {passive: mode === "passive", announce}); }

  #renderTicket(mode) {
    const view = this.view, revision = String(this.data.summary.revision);
    ui.detailHeading.textContent = stripBidi(this.data.summary.title);
    this.#render(this.#ticketNodes(), mode);
    // A host drop must target the detail installed in the pane, even while its next read is pending.
    if (view !== this.view || !this.#selectionPending) return;
    this.#selectionPending = false;
    if (!this.readOnly) this.host.selectTicket(view, revision);
  }

  #scheduleQuietCheck() {
    clearTimeout(this.#quietTimer);
    const at = nextStepRefreshAt(this.data?.step);
    if (!at) return;
    this.#quietTimer = setTimeout(() => { if (this.view?.kind === "ticket" && this.data) this.repaint(); }, Math.max(250, Math.min(2_147_483_647, at - Date.now() + 50)));
    this.#quietTimer.unref?.();
  }

  #sectionError(id, error) {
    if (id === "relations") this.deps.markRelationsIncomplete();
    this.sections.set(id, {...(this.sections.get(id) ?? emptyPage()), status: "error", error: failureText(error)});
    return settledFailure(error) ? null : error;
  }

  async #readRelations(signal) {
    try { await this.#readSection("relations", false, signal); const rel = this.sections.get("relations"); this.deps.updateRelations(rel?.rows ?? [], Boolean(rel?.next)); return null; }
    catch (error) { if (interrupted(error)) throw error; return this.#sectionError("relations", error); }
  }

  async #ticket(signal, mode) {
    const {project, id} = this.view;
    const reply = await this.app.reader.json(paths.ticket(project, id), "decodeTicketDetail", {project_id: project, parent_id: id}, signal);
    signal.throwIfAborted();
    this.data = reply.data.item;
    this.#selectionPending = !this.readOnly;
    this.deps.updateDetail(this.data);
    if (this.data.summary.trashed) {
      this.host.deselect(this.view);
      this.#abortSections();
      return;
    }
    if (this.readOnly) this.host.deselect(this.view);
    this.#scheduleQuietCheck();
    const relFailure = await this.#readRelations(signal);
    await loadOptionalTicketReads(this, "ticket", signal);
    const failure = (await this.#loadActiveSegment(signal, mode)) ?? relFailure;
    signal.throwIfAborted();
    if (failure && mode === "passive") { this.#renderTicket(mode); throw failure; }
    if (failure) this.app.onFailed?.(failure);
  }

  get readOnly() {
    return Boolean(this.data?.summary.trashed || this.app.state.projects?.find(row => row.id === this.view?.project)?.archived);
  }

  #abortSections() {
    for (const lane of this.lanes.values()) lane.abort();
    this.sections.clear(); this.open.clear(); this.extras = {};
    this.notesState.reset(); this.textInspector.teardown();
  }

  async #loadActiveSegment(signal, mode) {
    let failure = null;
    for (const section of this.#activeSectionIds(mode === "passive")) {
      try { await this.#readSection(section, false, signal); }
      catch (error) { if (interrupted(error)) throw error; failure ??= this.#sectionError(section, error); }
    }
    const seg = this.segmentState.activeFor("ticket");
    if (seg === "files") await loadOptionalTicketReads(this, "files", signal);
    else if (seg === "work") failure ??= await loadWorkSubmissions(this, false, signal);
    return failure;
  }

  #ticketNodes() {
    const repaint = () => this.repaint();
    return ticketDetail(this.data, {...buildTicketPaneContext(this, repaint, announce), ...bindNotesContext(this, repaint, announce)});
  }

  async #readSection(id, more, signal) {
    const section = sections.find(item => item.id === id), current = this.sections.get(id) ?? emptyPage();
    const result = await this.app.reader.page(cursor => this.#sectionPath(id, cursor), more ? current.next : null,
      section.decoder, {project_id: this.view.project, parent_id: this.view.id}, signal);
    signal.throwIfAborted();
    const rows = more && !result.reset ? [...current.rows, ...result.data.rows] : result.data.rows;
    this.sections.set(id, {rows, next: result.data.has_more ? result.data.next_cursor : null, status: "ready", error: null});
    if (id === "attachments") await refreshHandles(this, signal);
    if (id === "history") await this.notesState.reconcileHistory(rows, {reader: this.app.reader, project: this.view.project, parentKind: "ticket", parentId: this.view.id, signal, more});
  }

  toggleSection(id) {
    if (this.open.has(id)) { this.open.delete(id); this.lanes.get(id)?.abort(); this.sections.delete(id); return this.#renderTicket("passive"); }
    this.open.add(id); return this.loadSection(id, false);
  }

  async loadSection(id, more) {
    const view = this.view, lane = this.lanes.get(id) ?? new Lane();
    this.lanes.set(id, lane); this.sections.set(id, {...(this.sections.get(id) ?? emptyPage()), status: "loading"});
    this.#renderTicket("passive");
    try {
      await this.app.run(lane, signal => this.#readSection(id, more, signal));
      if (id === "relations") { const rel = this.sections.get("relations"); this.deps.updateRelations(rel?.rows ?? [], Boolean(rel?.next)); }
    } catch (error) { if (interrupted(error)) return; const fail = this.#sectionError(id, error); if (fail) this.app.onFailed?.(fail); }
    if (this.view === view) this.#renderTicket("passive");
  }

  repaint() {
    const kind = this.view?.kind;
    if (kind === "ticket" && this.data) this.#renderTicket("passive");
    const group = groupFor(this);
    if (group) this.#render(group.nodes(), "passive");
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
      const result = await this.app.run(this.lane, signal => this.app.reader.page(cursor => paths.received(project, id, cursor), this.received.next, "decodeAgentReceived", {project_id: project, parent_id: id}, signal));
      this.received = {rows: result.reset ? result.data.rows : [...this.received.rows, ...result.data.rows], next: result.data.has_more ? result.data.next_cursor : null, status: "ready"};
    } catch (error) { if (interrupted(error)) return; this.received = {...this.received, error: failureText(error)}; }
    if (this.view === view) this.#render(this.#sessionNodes(), "passive");
  }

  async openMessage(row) {
    const {project, id} = this.view, view = this.view, lane = this.lanes.get("message") ?? new Lane();
    this.message = {text: null}; this.#render(this.#sessionNodes(), "passive"); this.lanes.set("message", lane);
    try { this.message = {text: await this.app.run(lane, signal => this.app.reader.text(paths.message(project, id, row.message_id), signal))}; }
    catch (error) { if (interrupted(error)) return; this.message = {error: failureText(error)}; }
    if (this.view === view) { this.#render(this.#sessionNodes(), "passive"); ui.detailBody.querySelector("[data-key='message:full']")?.focus(); }
  }

  closeMessage() { this.message = null; this.#render(this.#sessionNodes(), "passive"); ui.detailBody.querySelector("[data-key='more:received'], .records button")?.focus(); }
}
