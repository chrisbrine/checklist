import {appendBatchMembers, batchDetailPath, renderBatchDetail} from "./batch-view.js";
import {bindNotesContext, historyRouteFor, renderNotesPanel} from "./detail-notes.js";
import {button, note} from "./dom.js";
import {epicDetailPath, epicTicketsPath, renderEpicDetail} from "./epic-detail.js";
import {announce} from "./layout.js";
import {failureText, interrupted} from "./loader.js";
import {renderTriageDetail, triagePaths} from "./triage-detail.js";

const decoders = {tickets: "decodeTriages", notes: "decodeTicketHistory", batches: "decodeTriageBatches", history: "decodeTriageStays"};
const isGroup = kind => ["epic", "triage", "batch"].includes(kind);

export function groupFor(pane) {
  if (!isGroup(pane.view?.kind)) return null;
  return pane.extras.group ??= new GroupPane(pane);
}

function pageRows(page, previous, key = "rows") {
  const data = page.data.tickets_page ?? page.data;
  const rows = data.units ? data.units.flatMap(unit => unit.ticket ? [unit.ticket] : []) : data.rows;
  const combined = previous && !page.reset ? [...previous[key], ...rows] : rows;
  return {[key]: combined, next: data.next_cursor, hasMore: data.has_more};
}

/** Each detail has its own page cursors and uses the same cancellable read lane and Back stack as tickets. */
class GroupPane {
  surface = "open";
  stayState = null;
  panels = {};
  detailsOpen = false;
  more = false;

  constructor(pane) {
    this.pane = pane;
    this.view = pane.view;
    this.reader = pane.app.reader;
    this.segment = pane.segmentState.activeFor("triage");
  }

  #triagePath(segment, cursor) {
    const {project, id} = this.view;
    if (segment === "notes") return historyRouteFor({project, parentKind: "triage", parentId: id, cursor});
    if (segment === "tickets") return triagePaths.members(project, id, cursor);
    if (segment === "history") return triagePaths.stays(project, id, this.stayState, cursor);
    return triagePaths[segment](project, id, cursor);
  }

  paths() {
    const {kind, project, id} = this.view;
    if (kind === "batch") return [batchDetailPath(project, id)];
    if (kind === "epic") return [epicDetailPath(project, id), epicTicketsPath(project, id, this.surface)];
    const paths = [this.#triagePath("tickets", null)];
    if (this.segment !== "tickets") paths.push(this.#triagePath(this.segment, null));
    return paths;
  }

  async #epic(scope, signal, more) {
    const {project, id} = this.view;
    const local = {project_id: project};
    const previous = more ? this.tickets : null;
    const build = cursor => epicTicketsPath(project, id, this.surface, cursor);
    const [catalog, tickets] = await Promise.all([
      more ? null : this.reader.json(epicDetailPath(project, id), "decodeEpics", local, signal),
      this.reader.page(build, previous?.next, "decodeRichTickets", local, signal),
    ]);
    signal.throwIfAborted();
    if (catalog) this.record = catalog.data.rows.find(row => row.id === scope.parent_id);
    this.tickets = {...pageRows(tickets, previous), surface: this.surface};
  }

  async #triage(scope, signal, more) {
    const segment = this.segment, previous = more ? this.panels[segment] : null;
    const read = (name, cursor) => this.reader.page(c => this.#triagePath(name, c), cursor, decoders[name], scope, signal);
    const [panel, members] = await Promise.all([
      read(segment, previous?.next), segment !== "tickets" && !more ? read("tickets", null) : null,
    ]);
    signal.throwIfAborted();
    const header = members ?? (segment === "tickets" ? panel : null);
    if (header) this.record = header.data.triage;
    const page = pageRows(panel, previous, segment === "history" ? "stays" : "rows");
    if (segment === "notes") {
      await this.pane.notesState.reconcileHistory(page.rows, {
        reader: this.reader, project: this.view.project, parentKind: "triage", parentId: this.view.id, signal, more,
      });
    }
    signal.throwIfAborted();
    this.panels[segment] = {...page, stayState: this.stayState};
  }

  async #batch(scope, signal, more) {
    const {project, id} = this.view;
    const page = await this.reader.page(c => batchDetailPath(project, id, c), more ? this.record.more_members : null,
      "decodeBatchDetail", scope, signal);
    signal.throwIfAborted();
    this.record = more && !page.reset ? appendBatchMembers(this.record, page.data.item) : page.data.item;
  }

  async load(signal) {
    const {kind, project, id} = this.view;
    const scope = {project_id: project, parent_id: id};
    const more = this.more;
    this.more = false;
    const read = {epic: this.#epic, triage: this.#triage, batch: this.#batch}[kind];
    try {
      await read.call(this, scope, signal, more);
      signal.throwIfAborted();
      this.error = null;
    } catch (error) {
      if (interrupted(error)) throw error;
      this.error = failureText(error);
      if (!more) this.record = null;
      if (![400, 404].includes(error.status)) throw error;
    }
    const {host} = this.pane;
    if (kind === "triage" && this.record && !this.pane.readOnly && host.can("ticket_selection")) {
      void host.ask("ticket_selection", {project_id: project, triage_id: id, revision: String(this.record.revision)}).catch(() => {});
    }
    return this.nodes();
  }

  #reload(more = false) {
    if (this.pane.view !== this.view || (more && this.pane.lane.busy)) return;
    this.more = more;
    void this.pane.load("enter").catch(error => { if (!interrupted(error)) this.pane.app.onFailed?.(error, "detail"); });
  }

  select(id) {
    if (this.view.kind !== "triage" || !this.pane.segmentState.select("triage", id)) return;
    this.segment = id;
    this.pane.app.main?.rememberWindow?.();
    this.#reload();
  }

  #triageContext() {
    const more = () => this.#reload(true);
    return {
      panels: this.panels, segment: this.segment,
      onMoreNotes: more, onMoreStays: more, onMoreBatches: more,
      onStayFilter: state => { this.stayState = state; this.#reload(); },
      onSegment: id => this.select(id),
      onOpenBatch: batch => void this.pane.show({
        kind: "batch", id: batch.id, project: batch.project_id, title: batch.name, row: batch,
      }, this.pane.trigger, {pushHistory: true}),
      notesPanel: () => renderNotesPanel({
        ...bindNotesContext(this.pane, () => this.pane.repaint(), announce),
        history: this.panels.notes, onMoreHistory: more,
      }),
    };
  }

  nodes() {
    const pane = this.pane, {kind, project} = this.view;
    const archived = pane.app.state.projects.find(p => p.id === project)?.archived;
    const ctx = {
      host: archived ? null : pane.host, announce, detailsOpen: this.detailsOpen,
      onToggleDetails: value => { this.detailsOpen = value; pane.repaint(); },
      onClose: () => pane.close(), onOpenTicket: ticket => void pane.openRelated(ticket),
      onMoreTickets: () => this.#reload(true), onMoreMembers: () => this.#reload(true),
      onCopyKey: key => void globalThis.navigator?.clipboard?.writeText?.(key)?.catch(() => {}),
      onBack: pane.canBack ? () => void pane.back() : null,
    };
    if (!this.record) return [note(this.error || "This record is no longer available.", "warning"), button("Close", ctx.onClose)];
    if (kind === "batch") return [renderBatchDetail(this.record, ctx)];
    if (kind === "triage") return [renderTriageDetail(this.record, {...ctx, ...this.#triageContext()})];
    return [renderEpicDetail(this.record, {
      ...ctx, tickets: this.tickets, onSurface: value => { this.surface = value; this.#reload(); },
    })];
  }
}
