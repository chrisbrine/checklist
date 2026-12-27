/* Test-only: a scripted desktop app around the Needs You page. Its draft lives in this process and not in the page, so a page that ends takes nothing along. */
import assert from "node:assert/strict";
import {test} from "node:test";
import {states} from "./needs-you-states.test.js";

const everything = ["chrome", "request_selection", "deselect", "draft_edit", "choose_file", "remove_file", "check_file", "relink_file", "look", "compare", "open_ticket", "native_sheet", "place", "media_receipts"];

/** The part of a desktop app that the page talks to: it names presentations, writes down everything that it is asked, and holds the draft by the rules of
 * `RequestDesk` in the Mac app: an edit that did not see the text of another window stands beside it as the second one. */
export class ScriptedApp {
  constructor(bench) { this.bench = bench; }

  asked = [];
  fields = {};
  files = {};
  presentation = 0;
  /** While this is a list, no reply to an edit leaves. */
  held = null;
  verdict = {state: "saved"};
  /** The version up to which only this page wrote, by field. */
  #own = {};

  hear({id, kind, fields}) {
    this.asked.push({kind, ...fields});
    const reply = this.#answer(kind, fields), send = () => this.reply(id, reply);
    if (kind === "draft_edit" && this.held) this.held.push(send);
    else void send();
  }

  #answer(kind, fields) {
    if (kind === "request_selection") { this.presentation += 1; return {presentation: `p${this.presentation}`, draft: JSON.stringify(this.draft)}; }
    if (kind !== "draft_edit") return {};
    if (fields.presentation !== `p${this.presentation}`) return null;
    return this.#edit(fields.field_id, Number(fields.seen), fields.value);
  }

  #edit(id, seen, value) {
    const field = this.fields[id] ??= {value: "", version: 0, second: null}, isSettled = field.second !== null && seen === field.version && [field.value, field.second].includes(value);
    if (isSettled) Object.assign(field, {value, second: null});
    else if (field.second !== null || seen < (this.#own[id] ?? 0)) field.second = value;
    else field.value = this.#part(value) ?? value;
    Object.assign(field, {version: field.version + 1, ...this.verdict});
    return {version: String(field.version), ...this.verdict};
  }

  #part(value) {
    if (!value.startsWith("{")) return null;
    const {option_ids: selections = [], custom_text: text = ""} = JSON.parse(value);
    return {selections, text};
  }

  /** Another window writes into the same question. */
  elsewhere(id, value) {
    const field = this.fields[id] ??= {value: "", version: 0, second: null};
    Object.assign(field, {value, version: field.version + 1, state: "saved"});
    this.#own[id] = field.version;
    return this.tell();
  }

  get draft() { return {presentation: `p${this.presentation}`, fields: this.fields, files: this.files}; }
  reply(id, value) { return this.bench.tab.run((at, given) => { window.replies?.[at]?.(given); }, id, value).catch(() => {}); }
  tell(more = {}) { return this.bench.tab.run(told => window.__checklistPage.draft(told), {...this.draft, ...more}); }
  /** A new visit of the page in this app. */
  open(given = states.form.given(), how = {}) { return this.bench.open({...given, hear: message => this.hear(message)}, {hostCan: everything, ...how}); }
  kinds(kind) { return this.asked.filter(one => one.kind === kind); }
}

/** The app showed the request, and its fields can be written. */
export const ready = tab => tab.until("the fields", () => { const area = document.querySelector("[data-key='field:window:text']"); return area && !area.readOnly; });

if (import.meta.main) {
  test("the scripted app refuses an edit of an old presentation and keeps the text of the one before", () => {
    const app = new ScriptedApp({tab: {run: async () => {}}});
    app.hear({id: 1, kind: "request_selection", fields: {}});
    app.hear({id: 2, kind: "draft_edit", fields: {presentation: "p1", field_id: "q", value: "West"}});
    app.hear({id: 3, kind: "draft_edit", fields: {presentation: "p0", field_id: "q", value: "East"}});
    assert.deepEqual([app.fields.q.value, app.kinds("draft_edit").length], ["West", 2]);
  });
}
