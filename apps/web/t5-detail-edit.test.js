/* Unit & contract tests for CL-864 T5 detail-edit.js (two-press intents, zero browser writes, Row 88 Trash guard). */
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {fileURLToPath} from "node:url";
import {
  askFactChange, askNewTicket, askTicketForm, canEditTicket, createDetailEditHandlers,
  detailEditModule, dispatchEditNextStep, measureAnchor, renderBrowserEditNotice,
  renderFactEditBar, renderNewTicketTrigger, renderTicketEditActions, stripBidi,
} from "./detail-edit.js";
import {writeMethods} from "./host.js";
import {TicketHost} from "./ticket-intents.js";

function fakeDom() {
  const make = (tag, ns = null) => {
    const attrs = {}, listeners = new Map(), children = [];
    const node = {
      tagName: tag.toUpperCase(), ns, className: "", dataset: {}, children,
      _text: "",
      get textContent() { return this._text + this.children.map(c => c.textContent).join(""); },
      set textContent(v) { this._text = String(v); this.children.length = 0; },
      setAttribute(k, v) { attrs[k] = String(v); },
      getAttribute(k) { return Object.hasOwn(attrs, k) ? attrs[k] : null; },
      addEventListener(type, fn) { (listeners.get(type) ?? listeners.set(type, []).get(type)).push(fn); },
      append(...items) { for (const i of items) if (i) this.children.push(i); },
      getBoundingClientRect() { return {left: 14.4, top: 28.6, width: 96.2, height: 31.8}; },
      click() { for (const fn of listeners.get("click") ?? []) fn({currentTarget: node}); },
      findAll(pred) {
        const out = [];
        const walk = n => { if (pred(n)) out.push(n); for (const c of n.children) walk(c); };
        walk(node);
        return out;
      },
    };
    return node;
  };
  const prev = globalThis.document;
  globalThis.document = {
    createElement: tag => make(tag),
    createElementNS: (ns, tag) => make(tag, ns),
  };
  return () => { globalThis.document = prev; };
}

function makeDesktopHost(caps = ["ticket_change", "ticket_form", "new_ticket"]) {
  const sent = [];
  const host = new TicketHost({
    __checklistHost: {
      version: 1, modifier: "⌘", capabilities: caps,
      request: async (kind, payload) => { sent.push({kind, payload}); return {}; },
    },
  });
  return {host, sent};
}

const draftSummary = {
  id: "task-1", project_id: "proj-demo", key: "CL-101", title: "Draft work", revision: "7",
  status_name: "Queued", status_category: "queued", readiness: "draft", priority: "high",
  actual_assignee: null, planned_assignee: null, epic_id: null, epic_name: "", tags: [], archived: false, trashed: false,
};

test("detailEditModule advertises T5 readiness and closed field/form lists", () => {
  assert.equal(detailEditModule.ticket, "T5");
  assert.equal(detailEditModule.ready, true);
  assert.deepEqual([...detailEditModule.fields], ["status", "priority", "tags", "assignee", "epic"]);
  assert.deepEqual([...detailEditModule.forms], ["title", "brief", "acceptance", "links", "archive"]);
});

test("desktop fact bar sends closed two-press ticket_change intents with finite anchors and zero new values", async t => {
  t.after(fakeDom());
  const {host, sent} = makeDesktopHost();
  const bar = renderFactEditBar(draftSummary, {host});
  const buttons = bar.findAll(n => n.tagName === "BUTTON");
  const keys = buttons.map(b => b.dataset.key);
  assert.deepEqual(keys, ["edit-fact:status", "edit-fact:ready", "edit-fact:priority", "edit-fact:assignee", "edit-fact:epic", "edit-fact:tags"]);
  for (const btn of buttons) {
    assert.equal(btn.getAttribute("title"), null, "no tooltip-only info");
    btn.click();
  }
  await Promise.resolve();
  assert.equal(sent.length, 6);
  assert.deepEqual(sent.map(s => s.kind), Array(6).fill("ticket_change"));
  assert.deepEqual(sent.map(s => s.payload.what), ["status", "status", "priority", "assignee", "epic", "tags"]);
  for (const {payload} of sent) {
    assert.equal(payload.project_id, "proj-demo");
    assert.equal(payload.task_id, "task-1");
    assert.equal(payload.revision, "7");
    assert.deepEqual(JSON.parse(payload.anchor), {x: 14, y: 29, width: 96, height: 32});
    assert.deepEqual(Object.keys(payload).sort(), ["anchor", "project_id", "revision", "task_id", "what"]);
  }
});

test("desktop ticket form actions and New Ticket trigger send closed ticket_form and new_ticket intents", async t => {
  t.after(fakeDom());
  const {host, sent} = makeDesktopHost();
  const actions = renderTicketEditActions(draftSummary, {host});
  assert.deepEqual(actions.findAll(n => n.tagName === "BUTTON").map(b => b.textContent), ["Edit…", "Links…", "Archive…"]);
  for (const btn of actions.findAll(n => n.tagName === "BUTTON")) btn.click();

  const archived = {...draftSummary, archived: true};
  const archivedActions = renderTicketEditActions(archived, {host});
  assert.equal(archivedActions.findAll(n => n.tagName === "BUTTON")[2].textContent, "Unarchive…");

  const newBtn = renderNewTicketTrigger({host, projectId: "proj-demo", epicId: "epic-1"});
  assert.ok(newBtn);
  assert.match(newBtn.textContent, /New ticket…/);
  newBtn.click();
  await Promise.resolve();

  assert.deepEqual(sent.map(s => [s.kind, s.payload.form ?? s.payload.epic_id]), [
    ["ticket_form", "title"],
    ["ticket_form", "links"],
    ["ticket_form", "archive"],
    ["new_ticket", "epic-1"],
  ]);
});

test("browser mode renders plain facts without dead controls, hides New Ticket/edit sheets and shows single-line notice", t => {
  t.after(fakeDom());
  const browserHost = new TicketHost({});
  const populated = {
    ...draftSummary,
    actual_assignee: "Painter\u202E",
    tags: [{id: "t1", name: "Audio"}],
  };
  const bar = renderFactEditBar(populated, {host: browserHost, epicName: "Sound\u2066"});
  assert.equal(bar.findAll(n => n.tagName === "BUTTON").length, 0, "browser draws zero dead buttons");
  assert.doesNotMatch(bar.textContent, /[\u202E\u2066]|Assign…|Tag…|Epic…|None|Unassigned/);
  assert.match(bar.textContent, /Painter/);
  assert.match(bar.textContent, /Sound/);
  assert.match(bar.textContent, /Audio/);

  assert.equal(renderTicketEditActions(populated, {host: browserHost}), null);
  assert.equal(renderNewTicketTrigger({host: browserHost, projectId: "proj-demo"}), null);
  const notice = renderBrowserEditNotice(browserHost);
  assert.equal(notice.textContent, "Everything else is changed in the Checklist desktop app.");
  assert.equal(renderBrowserEditNotice(makeDesktopHost().host), null);
});

test("Row 88 limitation: trashed tickets are strictly read-only with zero edit/move/restore controls", async t => {
  t.after(fakeDom());
  const {host, sent} = makeDesktopHost();
  const trashed = {...draftSummary, trashed: true};
  assert.equal(canEditTicket(trashed), false);
  const bar = renderFactEditBar(trashed, {host});
  assert.equal(bar.findAll(n => n.tagName === "BUTTON").length, 0);
  assert.match(bar.textContent, /In Trash · Read only/);
  assert.equal(renderTicketEditActions(trashed, {host}), null);
  await assert.rejects(askFactChange(host, trashed, "status"));
  await assert.rejects(askTicketForm(host, trashed, "archive"));
  assert.equal(sent.length, 0);
});

test("dispatchEditNextStep matches frozen next-step.json canonical actions and rejects forged fields", async () => {
  const nextStepFixture = JSON.parse(
    readFileSync(fileURLToPath(new URL("../macos/Tests/Shared/next-step.json", import.meta.url)), "utf8"),
  );
  const {host, sent} = makeDesktopHost();
  const handlers = createDetailEditHandlers(host, () => draftSummary);
  const expectedByAction = {
    "ticket_change:status": ["ticket_change", "status"],
    "ticket_form:brief": ["ticket_form", "brief"],
    "ticket_form:archive": ["ticket_form", "archive"],
  };

  const handledCases = [];
  for (const row of nextStepFixture.cases) {
    const step = row.expected;
    const before = sent.length;
    const isT5 = Object.hasOwn(expectedByAction, step.action);
    assert.equal(handlers.onNextStepAction(step), isT5, `${row.name}: action=${step.action}`);
    await Promise.resolve();
    if (isT5) {
      handledCases.push(step.action);
      assert.equal(sent.length, before + 1, `${row.name} must emit one desktop intent`);
      const last = sent.at(-1);
      assert.deepEqual([last.kind, last.payload.what ?? last.payload.form], expectedByAction[step.action], row.name);
    } else {
      assert.equal(sent.length, before, `${row.name} must not emit a T5 intent`);
    }
  }
  assert.ok(handledCases.includes("ticket_change:status"), "covers Mark Ready & Reopen");
  assert.ok(handledCases.includes("ticket_form:brief"), "covers Edit brief");
  assert.ok(handledCases.includes("ticket_form:archive"), "covers Unarchive");
  assert.equal(dispatchEditNextStep(host, draftSummary, {button: "Mark Ready", action: "open_request"}).handled, false);
  assert.equal(dispatchEditNextStep(host, draftSummary, {button: "mark_ready"}).handled, false);

  await assert.rejects(askFactChange(host, draftSummary, "trash"));
  await assert.rejects(askTicketForm(host, draftSummary, "delete"));
  await assert.rejects(askNewTicket(host, {projectId: ""}));
  assert.deepEqual(measureAnchor({getBoundingClientRect: () => ({left: NaN, top: Infinity, width: -5, height: 10})}), {x: 0, y: 0, width: 0, height: 10});
  assert.equal(stripBidi("Hi\u202E\0World"), "HiWorld");
});

test("zero new browser write authority: detail-edit.js never imports host.js/write-view.js or calls fetch", () => {
  assert.deepEqual([...writeMethods].sort(), ["human_request_answer", "human_request_cancel", "human_request_snooze", "message_send"]);
  const source = readFileSync(fileURLToPath(new URL("./detail-edit.js", import.meta.url)), "utf8");
  assert.doesNotMatch(source, /from\s+["']\.\/(host|write-view)\.js["']/);
  assert.doesNotMatch(source, /\bfetch\s*\(/);
  assert.doesNotMatch(source, /\b(task_transition|task_edit|task_archive|task_create|task_link|group_membership)\b/);
});
