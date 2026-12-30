/* What the owner filled in so far. In a browser the page itself keeps it, in memory only. In a desktop app each change is handed over in the event that made
 * it, without a timer and without a queue, and the page shows what the app says about it. Both kinds are used in the same way. */
import {plain} from "./needs-you-text.js";

const blank = () => Object.create(null);

/** What a change of one question leaves of its answer. An own answer to a single choice takes the place of the options, and the other way round. */
function changed(field, before, change) {
  const next = {...before, ...change}, isSingle = field.kind === "choice" && !field.multiple;
  if (isSingle && change.chosen?.length) next.text = "";
  if (isSingle && change.text?.trim()) next.chosen = [];
  return next;
}

/** The draft of a browser. It lives beside the state of the form in `OwnerWrites`, which clears it after a recorded answer. */
export class PageDraft {
  isReady = true;
  constructor(form) { this.form = form; }

  get #parts() {
    const {draft} = this.form;
    draft.uploads ??= blank();
    draft.inspected ??= [];
    draft.text ??= blank();
    draft.selections ??= blank();
    draft.explanation ??= "";
    return draft;
  }

  text(id) { return this.#parts.text[id] ?? ""; }
  chosen(id) { return this.#parts.selections[id] ?? []; }
  get note() { return this.#parts.explanation; }
  set note(value) { this.#parts.explanation = value; }
  get isEmpty() { return !this.note.trim() && this.#hasNoAnswer && !Object.values(this.#parts.uploads).some(rows => rows.length); }
  get #hasNoAnswer() { return !Object.values(this.#parts.text).some(text => text.trim()) && !Object.values(this.#parts.selections).some(ids => ids.length); }

  write(field, change) {
    const {text, chosen} = changed(field, {text: this.text(field.id), chosen: this.chosen(field.id)}, change);
    this.#parts.text[field.id] = text;
    this.#parts.selections[field.id] = chosen;
  }

  /** As `requestState` of the shared core takes it. */
  get values() { return {text: this.#parts.text, selections: this.#parts.selections, files: this.#parts.uploads, explanation: this.note, inspected: this.#parts.inspected}; }

  /** Starts or goes on with the draft of this form. When it was written for an earlier form, this gives what was answered there and has to be answered again. */
  begin(form, fields) {
    const parts = this.#parts, lost = parts.form && parts.form !== form ? this.#carry(parts.fields, fields) : null;
    Object.assign(parts, {form, fields});
    return lost;
  }

  /** Texts of unchanged questions stay. Every choice has to be made again, and what was chosen before stands beside its question. */
  #carry(before, now) {
    const isSame = field => before.some(old => JSON.stringify(old) === JSON.stringify(field)), lost = new Map();
    const text = blank();
    for (const field of now) {
      const old = before.find(one => one.id === field.id), labels = this.chosen(field.id).map(id => old?.options.find(option => option.id === id)?.label).filter(Boolean);
      if (field.kind === "text" && isSame(field)) text[field.id] = this.text(field.id);
      else if (labels.length || this.text(field.id).trim()) lost.set(field.id, [...labels, this.text(field.id)].filter(Boolean).join(", "));
    }
    Object.assign(this.#parts, {text, selections: blank(), uploads: blank(), inspected: []});
    return lost;
  }

  mark() { return null; }
  files(id) { return {seen: 0, items: this.#parts.uploads[id] ?? []}; }
  add(id, items) { this.#parts.uploads[id] = items; }
  bindInspection(files) {
    const exact = JSON.stringify(files.map(file => [file.attachment_id, file.version, file.sha256, file.kept]));
    if (this.#parts.inspectionTarget !== exact) this.#parts.inspected = [];
    this.#parts.inspectionTarget = exact;
  }
  inspect(id, checked) {
    const rest = this.#parts.inspected.filter(item => item !== id);
    this.#parts.inspected = checked ? [...rest, id] : rest;
  }
}

/** What one change hands over: the text of a question, or for a question with options the part that changed. */
const handed = (field, part, {text, chosen}) => (part === "chosen" ? JSON.stringify({option_ids: chosen}) : field.kind === "choice" ? JSON.stringify({custom_text: text}) : text);
const numberOf = version => Number(version) || 0;
const words = list => (Array.isArray(list) ? list.filter(one => typeof one === "string") : []);
/** An answer as the app tells it: a text, or {selections, text}. */
const answerIn = value => (typeof value === "string" ? {text: value, chosen: []} : {text: typeof value?.text === "string" ? value.text : "", chosen: words(value?.selections)});

const states = new Set(["held", "saved", "unsaved"]);
const slowSave = 1_000;

/** The draft of a desktop app. The app owns the words, and this holds what stands in the fields. */
export class HostDraft {
  presentation = null;
  #entries = new Map();
  #files = new Map();

  /** `isTyping(id)` says whether the owner is in that field, and `onNews(id, text)` hears that the field or something beside it changed. */
  constructor(host, fields, {isTyping, onNews}) { Object.assign(this, {host, fields, isTyping, onNews}); }

  /** Before the app named its presentation nobody can write. */
  get isReady() { return this.presentation !== null; }

  #entry(id) {
    if (!this.#entries.has(id)) this.#entries.set(id, {text: "", chosen: [], seen: 0, turn: 0, open: 0, state: null, reason: null, since: 0, other: null, lost: new Set()});
    return this.#entries.get(id);
  }

  text(id) { return this.#entry(id).text; }
  chosen(id) { return this.#entry(id).chosen; }

  write(field, change) {
    const entry = this.#entry(field.id);
    Object.assign(entry, changed(field, entry, change));
    this.#hand(field, entry, change.chosen ? "chosen" : "text");
  }

  /** The value leaves the page here, in the same event. What the app answers later never changes the field. "Saved" was true for the text before. */
  #hand(field, entry, part) {
    entry.turn += 1;
    entry.open += 1;
    entry.lost.delete(part);
    const {turn} = entry, answer = this.host.ask("draft_edit", {presentation: this.presentation, field_id: field.id, seen: entry.seen, value: handed(field, part, entry)});
    if (entry.state !== "unsaved") entry.state = "held";
    this.#watch(field.id, entry);
    answer.then(reply => this.#heard(field.id, turn, reply), () => this.#refused(field.id, turn, part));
  }

  /** A save that takes long gets a word. Nothing waits for this clock. */
  #watch(id, entry) {
    if (entry.since) return;
    entry.since = Date.now();
    setTimeout(() => { if (entry.state === "held") this.onNews(id); }, slowSave);
  }

  #heard(id, turn, {version, state, reason} = {}) {
    const entry = this.#entry(id);
    entry.open -= 1;
    entry.seen = Math.max(entry.seen, numberOf(version));
    if (turn === entry.turn) this.#show(id, entry, state, reason);
  }

  /** The app did not take it, for example because the request changed in this moment. The text stays, and the next presentation gets it. */
  #refused(id, turn, part) {
    const entry = this.#entry(id);
    entry.open -= 1;
    if (turn !== entry.turn) return;
    entry.lost.add(part);
    this.#show(id, entry, "unsaved");
  }

  #show(id, entry, told, reason = null) {
    const state = states.has(told) ? told : "unsaved", isNews = entry.state !== state || entry.reason !== reason;
    Object.assign(entry, {state, reason});
    if (state !== "held") entry.since = 0;
    if (isNews) this.onNews(id, state === "unsaved" ? "Not saved" : null);
  }

  /** The app showed the request on its strip. What an earlier presentation did not take is handed over again. Its files belong to it alone, and the app tells those of this one. */
  present(presentation) {
    if (presentation !== this.presentation) this.#files.clear();
    this.presentation = presentation;
    for (const field of this.fields) for (const part of [...this.#entry(field.id).lost]) this.#hand(field, this.#entry(field.id), part);
  }

  /** The draft as the app has it, also when another window or the strip changed it. needs-you-host.js says what it holds. */
  take({presentation, fields = {}, files = {}}) {
    if (presentation !== this.presentation) return;
    const known = new Set(this.fields.map(field => field.id)), before = new Map([...known].map(id => [id, this.#look(id)]));
    for (const [id, told] of Object.entries(fields)) this.#merge(id, this.#entry(id), told);
    for (const [id, list] of Object.entries(files)) this.#list(id, list);
    for (const id of known) if (this.#look(id) !== before.get(id)) this.onNews(id);
  }

  /** The app counts the versions of a list of files within one presentation. An older list that arrives late changes nothing. */
  #list(id, {seen: told, items}) {
    const seen = numberOf(told);
    if (seen < this.files(id).seen) return;
    this.#files.set(id, {seen, items: (Array.isArray(items) ? items : []).map(file => ({...file, name: plain(file.name)}))});
  }

  /** What the page shows of a field. The app tells its draft after each save, and mostly nothing of it is new. */
  #look(id) { return JSON.stringify([this.text(id), this.chosen(id), this.mark(id), this.files(id)]); }

  /** Whether the text of this page stays in the field although the app has another one: it is the second one of a conflict, or the owner is typing. */
  #keeps(id, entry, text, second) { return entry.turn > 0 && (second === entry.text || (text !== entry.text && this.isTyping(id))); }

  /** While the owner types in a field, or while the app still has to answer, its text stays. The text of another window stands beside it, and counts as seen only
   * when it is settled: so the app keeps both when the owner types on. An older draft that arrives late changes nothing. */
  #merge(id, entry, {value, version: told, second = null, state, reason = null}) {
    const next = answerIn(value), version = numberOf(told);
    if (entry.open || version < entry.seen) return;
    const stays = this.#keeps(id, entry, next.text, second), other = stays ? next.text : second;
    entry.other = other === null ? null : {text: other, version};
    if (!stays) Object.assign(entry, next, {seen: version});
    if (states.has(state) && (!stays || second === entry.text)) Object.assign(entry, {state, reason});
  }

  /** What stands beside a field: whether its text is safe, and a second text for the same question. */
  mark(id) {
    const {state, reason, since, other} = this.#entry(id), isSlow = state === "held" && since && Date.now() - since >= slowSave;
    return {state: isSlow ? "slow" : state, reason, other: other?.text ?? null};
  }

  /** Settles two texts for one question, either way: the one that shall stay is handed over once more, by somebody who has seen both. */
  settle(id, usesOther) {
    const entry = this.#entry(id), {other} = entry;
    if (!other) return;
    Object.assign(entry, {seen: Math.max(entry.seen, other.version), other: null, ...(usesOther ? {text: other.text, chosen: []} : {})});
    this.#hand(this.fields.find(field => field.id === id), entry, "text");
    this.onNews(id);
  }

  files(id) { return this.#files.get(id) ?? {seen: 0, items: []}; }
}
