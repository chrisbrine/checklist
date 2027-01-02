/* The open request: its read, the parts of it that were opened, and the draft. The page that is drawn from it is in needs-you-request.js. */
import {releaseMedia} from "./dom.js";
import {ui} from "./layout.js";
import {interrupted} from "./loader.js";
import {ReadRefused} from "./read.js";
import {dropRequest, nameless} from "./needs-you-access.js";
import {PageCommands, isUncertain} from "./needs-you-commands.js";
import {HostDraft, PageDraft} from "./needs-you-draft.js";
import {fileItem} from "./needs-you-files.js";
import {isOpen, isProtected, rulesOf} from "./needs-you-model.js";
import {RequestRead, answerList, fileList, receiverList, requestKey, withForms} from "./needs-you-reads.js";
import {FileViewer} from "./needs-you-viewer.js";
import {isGone} from "./workspace-agents-reads.js";

const formOf = ({form_identity: identity, summary}) => identity ?? summary.form_revision;

export class RequestPane {
  #blank = {row: null, detail: null, newer: null, draft: null, error: null, ended: null, isLost: false, mode: null, hasNote: false};
  /** The app was asked to show this request on its strip. */
  #isShown = false;

  constructor(page) {
    Object.assign(this, this.#blank, {page, app: page.app, host: page.host, reader: new RequestRead(page.app), viewer: new FileViewer()});
    this.commands = new PageCommands(this);
    this.#reset();
  }

  #reset() {
    for (const list of this.lists?.values() ?? []) list.abort();
    /** What the reader opened, the long lists that were read, and what is known about each picture. */
    Object.assign(this, {opened: new Set(), lists: new Map(), pictures: new Map(), before: new Map()});
  }

  get key() { return this.row && requestKey(this.row); }
  get request() { return {project: this.row.project_id, id: this.row.id}; }
  get summary() { return this.detail?.summary ?? this.row; }
  get isOld() { return this.detail?.withheld === undefined; }
  /** The page has the form itself: always in a browser, and in an app only when the form is too long for the strip. */
  get hasForm() { return isOpen(this.detail.summary) && (this.host.hasStrip ? this.#form === "long" : this.commands.can("answer")); }
  get #form() { return rulesOf(this.app.core, this.detail).form; }
  get isProtected() { return isProtected(this.detail); }
  /** `ended` says why nothing of the request is here: it is "missing", the reader is "denied", or the project is "lost" to them. */
  get isGone() { return this.ended === "missing" || this.ended === "lost"; }

  /** Opens a request, and leaves the one before. */
  open(row) {
    this.clear();
    this.row = row;
    return this.load();
  }

  /** Nothing of a request stays on the screen, on the strip of the app or in memory. A draft of a browser stays with the forms of the app until the access ends. */
  clear() {
    if (this.#isShown && this.host.can("deselect")) this.host.ask("deselect").catch(() => {});
    this.#isShown = false;
    this.reader.abort();
    this.viewer.clear();
    this.#reset();
    Object.assign(this, this.#blank);
    this.commands.menu.clear();
    this.commands.isAsking = false;
    releaseMedia(ui.detailBody);
    ui.detailBody.replaceChildren();
  }

  /** What stands on the page now. A live change of one of these has to be read again. */
  paths() { return this.row ? [this.reader.path(this.request), ...[...this.lists.values()].map(list => list.path)] : []; }

  /** Reads the request and what was opened of it. Throws what a retry can mend, and the page keeps what it has. */
  async load() {
    const {row} = this;
    if (!row) return;
    if (!this.page.maySee(row.project_id)) return this.#end("lost");
    try {
      const item = await this.reader.read(this.request);
      if (this.row === row) this.#take(item);
    } catch (error) {
      if (interrupted(error) || this.row !== row) throw error;
      if (isGone(error)) return error instanceof ReadRefused ? this.#end("missing") : this.#end("denied", error);
      this.error = error;
      throw error;
    }
    const reads = await Promise.allSettled([...this.lists.values()].map(list => list.read())), failed = reads.find(({status}) => status === "rejected");
    if (failed) throw failed.reason;
  }

  /**
   * No retry can bring the request back. What was read of it goes at once, whatever else is still being read. Only of a missing request the title stays, and in a browser what
   * the owner wrote for it.
   */
  #end(ended, error = null) {
    if (this.ended === ended) return void (this.error = error);
    const {row, draft, host} = this, isMissing = ended === "missing", hadFocus = this.viewer.isOpen || ui.detailBody.contains(document.activeElement);
    this.clear();
    Object.assign(this, {row: isMissing ? row : nameless(row), draft: isMissing && !host.hasStrip ? draft : null, ended, error});
    if (!isMissing) dropRequest(this.page, row);
    this.page.draw();
    if (hadFocus) ui.detailHeading.focus({preventScroll: true});
  }

  /** The reader lost the project. False when nothing of the request has to stay. Only the choice of a command without a certain outcome has to, without a word of the request. */
  withdraw() {
    if (this.host.hasStrip || !isUncertain(this.app.writes, this.row)) return false;
    this.#end("lost");
    return true;
  }

  /** The reader may not see these files any more, and the open one can be one of them. */
  #hideFiles = () => {
    this.viewer.clear();
    this.draw();
  };

  #take(item) {
    Object.assign(this, {error: null, ended: null});
    const isChanged = this.detail && formOf(this.detail) !== formOf(item), before = this.detail;
    this.newer = isChanged && isOpen(item.summary) && (this.host.hasStrip || !this.draft.isEmpty || this.mode) ? item : null;
    if (this.newer) return;
    this.detail = {...item, answers: withForms(item.answers, item.forms)};
    if (!isOpen(item.summary)) this.mode = null;
    if (!before) this.#begin();
    this.#follow(before, isChanged);
  }

  /** What stands open when a request comes: the answers when it has one and is closed. */
  #begin() {
    if (!isOpen(this.detail.summary)) this.opened.add("answers");
    this.hasNote = false;
  }

  #follow(before, isChanged) {
    const {summary, fields} = this.detail, isNew = !before || isChanged || before.summary.revision !== summary.revision;
    if (this.host.hasStrip) {
      if (!before || isChanged) this.draft = new HostDraft(this.host, fields, {isTyping: id => this.isTyping(id), onNews: (id, text) => this.#news(id, text)});
      if (isNew) void this.present();
      return;
    }
    this.draft = new PageDraft(this.app.writes.form(this.commands.keys.answer));
    const lost = this.draft.begin(formOf(this.detail), fields);
    this.#bindFiles(before);
    if (isNew && lost) this.before = lost;
    this.hasNote ||= Boolean(this.draft.note.trim());
  }

  #bindFiles(before) {
    const files = this.detail.files ?? [];
    this.draft.bindInspection(files);
    if (before && JSON.stringify(before.files) !== JSON.stringify(files)) this.viewer.clear();
  }

  /** Asks the app to show this request on its strip. Without its answer nothing can be written here. */
  async present() {
    const {row, draft, detail: {summary}} = this;
    this.isLost = false;
    this.#isShown = true;
    try {
      const reply = await this.host.ask("request_selection", {...this.#ids(), revision: summary.revision, form_revision: summary.form_revision});
      if (this.row !== row || this.draft !== draft || this.detail.summary.revision !== summary.revision) return;
      draft.present(reply.presentation);
      if (reply.draft) this.takeDraft(reply.draft);
    } catch {
      if (this.row === row && this.draft === draft) this.isLost = !draft.isReady;
    }
    this.page.draw();
  }

  #ids() { return {project_id: this.row.project_id, request_id: this.row.id}; }

  takeDraft(draft) {
    const told = typeof draft === "string" ? JSON.parse(draft) : draft;
    if (this.draft instanceof HostDraft && told) this.draft.take(told);
  }

  #news(id, text) {
    if (text) this.app.notify(text);
    this.page.drawQuestion(id);
  }

  /** The new form of the agent takes the place of the one that the owner was reading. */
  showNewer() {
    if (!this.newer) return;
    const {newer} = this;
    this.newer = null;
    Object.assign(this, {mode: null, opened: new Set()});
    const before = this.detail;
    this.detail = {...newer, answers: withForms(newer.answers, newer.forms)};
    this.#follow(before, true);
    this.page.draw();
    ui.detailHeading.focus({preventScroll: true});
  }

  isTyping(id) { return document.activeElement?.dataset?.key === `field:${id}:text`; }
  field(id) { return this.detail.fields.find(field => field.id === id); }

  /** A change of one answer. In an app it is handed over before this returns. A text changes nothing outside its question and the buttons, and a form can be long. */
  write(id, change) {
    if (!this.draft.isReady || this.commands.isBusy) return;
    this.draft.write(this.field(id), change);
    this.before.delete(id);
    if (change.chosen) this.draw();
    else this.page.drawQuestion(id);
  }

  writeNote(text) {
    if (this.commands.isBusy) return;
    this.draft.note = text;
    if (this.mode) this.draw();
    else this.page.drawQuestion(null);
  }

  /** The way of answering: the form, a question to the agent, that it cannot be done, or to cancel. All of them share one text, and it stays. */
  setMode(mode) {
    this.mode = mode;
    this.draw();
    ui.detailBody.querySelector(mode ? "[data-key='note']" : "[data-key='action:answer'], [data-key='action:clarification']")?.focus();
  }

  openNote() {
    this.hasNote = true;
    this.draw();
    ui.detailBody.querySelector("[data-key='note']")?.focus();
  }

  /** Moves to a question, for example to the one that still needs something. */
  showField(id, part = "input:not(:disabled), textarea, button") {
    const question = [...ui.detailBody.querySelectorAll("[data-item]")].find(node => node.dataset.item === `question:${id}`);
    question?.querySelector(part)?.focus();
  }

  /** Asks the app for something about the files of a question, with what the page shows at this moment. What becomes of it comes back with the draft. */
  askFile(kind, id, file) {
    const {presentation} = this.draft, fields = {presentation, field_id: id, files_seen: this.draft.files(id).seen, file};
    this.host.ask(kind, fields).catch(() => this.app.notify("The app did not do this. Try once more."));
  }

  toggle(part) {
    if (this.opened.has(part)) this.opened.delete(part);
    else this.opened.add(part);
    if (part.startsWith("file:") && this.opened.has(part)) return this.#openFiles(part);
    return this.draw();
  }

  async #openFiles(part) {
    const row = this.row, pane = ui.detailBody.closest(".pane");
    const top = pane.scrollTop, pageTop = window.scrollY;
    await this.readList(part);
    // A late reply must not follow the reader to a different request or undo their scroll.
    if (this.row !== row || !this.opened.has(part) || pane.scrollTop !== top || window.scrollY !== pageTop) return;
    const first = ui.detailBody.querySelector(`[data-key="${CSS.escape(part)}"]`)?.closest(".fold")?.querySelector(".ask-files li");
    first?.scrollIntoView({block: "nearest"});
  }

  #newList(name) {
    const [kind, id] = [name.slice(0, name.indexOf(":")), name.slice(name.indexOf(":") + 1)];
    if (kind === "file") return fileList(this.app, this.request, id, this.#hideFiles);
    return kind === "receivers" ? receiverList(this.app, this.request, id, () => this.draw()) : answerList(this.app, this.request, () => this.draw());
  }

  /** Reads one of the long lists, for the first time or again. `more` asks for its next page. */
  async readList(name, more = false) {
    const list = this.lists.get(name) ?? this.#newList(name);
    this.lists.set(name, list);
    const read = (more ? list.more() : list.read()).catch(() => {}); // The list keeps its failure and shows it.
    this.draw();
    await read;
    this.draw();
  }

  closeList(name) {
    this.lists.get(name)?.abort();
    this.lists.delete(name);
    this.draw();
  }

  /** A file as the page can show it, with the address of exactly this version. */
  item(file) { return fileItem(file, this.row.project_id, this.app.media(this.row.project_id).selector); }

  /** Remembers what the page learned about a picture: that it has see-through parts, or that it could not be shown. */
  notePicture(key, fact) {
    if (this.pictures.get(key) === fact) return;
    this.pictures.set(key, fact);
    if (fact === "broken") this.app.probeSession?.();
    this.draw();
  }

  draw() { this.page.drawRequest(); }
}
