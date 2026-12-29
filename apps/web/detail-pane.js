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
const sectionPath = (id, cursor, {project, id: ticket}) => id === "history" ? paths.history(project, ticket, cursor)
  : id === "attachments" ? ticketReads.attachmentsMore(project, ticket, cursor) : paths.section(project, ticket, id, cursor);

/** The detail pane: one ticket, request or agent session at a time, with 16-record Back stack and live dependency tracking. */
export class DetailPane {
  lane = new Lane(); lanes = new Map(); view = null; open = new Set(); openSources = new Set(); sections = new Map();
  history = new BackStack(); deps = new TicketDependencyTracker(); segmentState = new DetailSegmentState();
  textInspector = new TextFileInspector(); notesState = new NotesPanelState(); data = null; message = null; received = null;
  extras = {requests: null, earlierFiles: null, submissions: null, submission: null, selectedSubmissionId: null, handles: null};
  flags = {meta: false, briefSource: false, earlier: false, menu: false, submissionLoading: false};
  /** The pane `tells` above its contents that they are old: the live updates need no line for it elsewhere. */
  tells = true; #quietTimer = null; #selectionPending = false; #isRead = false; #old = null;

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
    this.#selectionPending = this.#isRead = false; this.#old = null;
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
      ...[...this.#activeSectionIds()].map(id => sectionPath(id, null, v)), ...this.#workPaths(v)];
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

  close() { this.clear(); this.app.state.selected = null; this.app.onViewChanged?.(); showList(this.trigger); this.app.main?.rememberWindow?.(); this.app.main?.render?.("passive"); }

  clear() { this.host.deselect(this.view); this.history.clear(); this.#reset(); this.view = null; ui.detailHeading.textContent = "Details"; ui.detailBody.replaceChildren(note(placeholder, "hint")); }

  selectSegment(id) {
    if (this.view?.kind === "triage") return groupFor(this).select(id);
    if (this.view?.kind !== "ticket" || this.data?.summary.trashed || !this.segmentState.select("ticket", id)) return;
    this.app.main?.rememberWindow?.(); this.#ensureSegment(id); this.repaint();
  }

  #ensureSegment(id) {
    const missing = name => !this.sections.get(name) || this.sections.get(name).status === "error";
    if (id === "files") { if (missing("attachments")) void this.loadSection("attachments", false); if (!this.extras.earlierFiles) void this.#loadExtra("files"); }
    if (id === "notes" && missing("history")) void this.loadSection("history", false);
    if (id === "work" && (!this.extras.submissions || this.extras.submissions.status === "error")) void this.loadWork(false);
  }

  openEmbeddedMedia(ref, trigger) { return openEmbeddedMedia(this, ref, trigger, announce); }

  #lane(key) { let lane = this.lanes.get(key); if (!lane) { lane = new Lane(); this.lanes.set(key, lane); } return lane; }
  async #runFor(lane, view, work) {
    let sig = null;
    try { return {ok: true, value: await this.app.run(lane, s => { sig = s; return work(s); }), live: this.view === view && !sig?.aborted}; }
    catch (error) { return {ok: false, error, live: !interrupted(error) && this.view === view && !sig?.aborted}; }
  }

  async loadWork(more = false) {
    const view = this.view; if (view?.kind !== "ticket") return;
    this.flags.submissionLoading = true;
    this.extras.submissions = {...(this.extras.submissions ?? emptyPage()), status: "loading", error: null};
    this.repaint();
    const res = await this.#runFor(this.#lane("extra:work"), view, signal => loadWorkSubmissions(this, more, signal));
    if (!res.live) return;
    this.flags.submissionLoading = false;
    if (res.ok && res.value) this.app.onFailed?.(res.value, "detail");
    this.repaint();
  }

  async #loadExtra(kind) {
    const view = this.view; if (view?.kind !== "ticket") return;
    const res = await this.#runFor(this.#lane(`extra:${kind}`), view, signal => loadOptionalTicketReads(this, kind, signal));
    if (res.live) this.repaint();
  }

  #handleLoadError(view, error, mode) {
    if (view.kind === "ticket" && error instanceof ReadRefused && error.status === 404) {
      this.#render([note("This ticket was permanently removed.", "warning"), button("Close", () => this.close(), {data: {key: "detail:close-missing"}})], mode);
      return true;
    }
    if (settledFailure(error) || !this.#isRead) this.#render([note(failureText(error), "warning")], mode);
    else if (!error.isTold) this.#keepOld(error);
    if (settledFailure(error)) return true;
    if (mode === "passive") throw error;
    this.app.onFailed?.(error, "detail"); // It is read again like a list.
    return error;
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
        this.#isRead = true; this.#old = null;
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

  #render(nodes, mode) { replace(ui.detailBody, this.#old ? [this.#old, ...nodes] : nodes, {passive: mode === "passive", announce}); }
  #keepOld(error) { this.#old?.remove(); this.#old = note(failureText(error, false, "shown"), "warning"); ui.detailBody.prepend(this.#old); }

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

  #syncRelations() { const rel = this.sections.get("relations"); this.deps.updateRelations(rel?.rows ?? [], Boolean(rel?.next)); }

  async #readRelations(signal, view = this.view) {
    this.lanes.get("relations")?.abort();
    try { await this.#readSection("relations", false, signal, view); this.#syncRelations(); return null; }
    catch (error) { if (interrupted(error)) throw error; return this.#sectionError("relations", error); }
  }

  async #ticket(signal, mode) {
    const view = this.view, {project, id} = view;
    const reply = await this.app.reader.json(paths.ticket(project, id), "decodeTicketDetail", {project_id: project, parent_id: id}, signal);
    signal.throwIfAborted();
    this.data = reply.data.item;
    this.#selectionPending = !this.readOnly;
    this.deps.updateDetail(this.data);
    if (this.data.summary.trashed) {
      this.host.deselect(view);
      this.#abortSections();
      return;
    }
    if (this.readOnly) this.host.deselect(view);
    this.#scheduleQuietCheck();
    const relFailure = await this.#readRelations(signal, view);
    await loadOptionalTicketReads(this, "ticket", signal);
    const failure = (await this.#loadActiveSegment(signal, mode, view)) ?? relFailure;
    signal.throwIfAborted();
    // The section says it itself, and all others are new.
    if (failure && mode === "passive") { this.#isRead = true; this.#old = null; this.#renderTicket(mode); throw Object.assign(failure, {isTold: true}); }
    if (failure) this.app.onFailed?.(failure, "detail");
  }

  get readOnly() {
    return Boolean(this.data?.summary.trashed || this.app.state.projects?.find(row => row.id === this.view?.project)?.archived);
  }

  #abortSections() {
    for (const lane of this.lanes.values()) lane.abort();
    this.sections.clear(); this.open.clear(); this.extras = {};
    this.notesState.reset(); this.textInspector.teardown();
  }

  async #loadActiveSegment(signal, mode, view = this.view) {
    let failure = null;
    for (const section of this.#activeSectionIds(mode === "passive")) {
      this.lanes.get(section)?.abort();
      try { await this.#readSection(section, false, signal, view); }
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

  async #readSection(id, more, signal, view = this.view) {
    const section = sections.find(item => item.id === id), current = this.sections.get(id) ?? emptyPage();
    const result = await this.app.reader.page(cursor => sectionPath(id, cursor, view), more ? current.next : null,
      section.decoder, {project_id: view.project, parent_id: view.id}, signal);
    signal.throwIfAborted();
    if (this.view !== view) return;
    const rows = more && !result.reset ? [...current.rows, ...result.data.rows] : result.data.rows;
    this.sections.set(id, {rows, next: result.data.has_more ? result.data.next_cursor : null, status: "ready", error: null});
    if (id === "attachments") await refreshHandles(this, signal);
    if (id === "history" && this.view === view) await this.notesState.reconcileHistory(rows, {reader: this.app.reader, project: view.project, parentKind: "ticket", parentId: view.id, signal, more});
  }

  toggleSection(id) {
    if (this.open.has(id)) { this.open.delete(id); this.lanes.get(id)?.abort(); this.sections.delete(id); return this.data ? this.#renderTicket("passive") : null; }
    this.open.add(id); return this.loadSection(id, false);
  }

  async loadSection(id, more) {
    const view = this.view; if (view?.kind !== "ticket") return;
    this.sections.set(id, {...(this.sections.get(id) ?? emptyPage()), status: "loading"});
    if (this.data) this.#renderTicket("passive");
    const res = await this.#runFor(this.#lane(id), view, signal => this.#readSection(id, more, signal, view));
    if (!res.live) return;
    if (res.ok && id === "relations") this.#syncRelations();
    if (!res.ok) { const fail = this.#sectionError(id, res.error); if (fail) this.app.onFailed?.(fail, "detail"); }
    if (this.data) this.#renderTicket("passive");
  }

  repaint() {
    const kind = this.view?.kind, group = groupFor(this);
    if (kind === "ticket" && this.data) this.#renderTicket("passive");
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
    const view = this.view; if (view?.kind !== "session" || !this.received?.next) return;
    const {project, id} = view;
    const res = await this.#runFor(this.lane, view, signal => this.app.reader.page(cursor => paths.received(project, id, cursor), this.received.next, "decodeAgentReceived", {project_id: project, parent_id: id}, signal));
    if (!res.live) return;
    if (!res.ok) this.received = {...(this.received ?? emptyPage()), error: failureText(res.error)};
    else if (this.received) this.received = {rows: res.value.reset ? res.value.data.rows : [...this.received.rows, ...res.value.data.rows], next: res.value.data.has_more ? res.value.data.next_cursor : null, status: "ready"};
    else return;
    this.#render(this.#sessionNodes(), "passive");
  }

  async openMessage(row) {
    const view = this.view; if (view?.kind !== "session") return;
    this.message = {text: null}; this.#render(this.#sessionNodes(), "passive");
    const res = await this.#runFor(this.#lane("message"), view, signal => this.app.reader.text(paths.message(view.project, view.id, row.message_id), signal));
    if (!res.live) return;
    this.message = res.ok ? {text: res.value} : {error: failureText(res.error)};
    this.#render(this.#sessionNodes(), "passive"); ui.detailBody.querySelector("[data-key='message:full']")?.focus();
  }

  closeMessage() { this.lanes.get("message")?.abort(); this.message = null; if (this.view?.kind === "session") { this.#render(this.#sessionNodes(), "passive"); ui.detailBody.querySelector("[data-key='more:received'], .records button")?.focus(); } }
}
