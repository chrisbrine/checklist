/* Test-only: made-up requests for the five main states of the Needs You page and for the rarer ones. The browser tests and the pictures of the review use them. */
import assert from "node:assert/strict";
import {test} from "node:test";
import {answer, choice, digest, field, file, minutesAgo, receiver, request, ticket} from "./needs-you-bench.test.js";

const dates = choice("day", "Which release date?", ["Monday 4 January", "Friday 8 January"]);
const release = more => request("day", "Which release date?", [dates], {description: "Both days fit the plan. The later one leaves two more days for tests.\n\nThe notes for the release are ready in both cases.",
  summary: {blocking: true, ...more?.summary}, ...more, answer_total: "1", every: [asked], answers: [asked]});
const asked = answer("ans-1", [], {action: "clarification", complete: false, explanation: "Does the later day still leave room for a repeat?", created_at: minutesAgo(1300), recipients: [receiver(1, "Painter", "acknowledged")], recipient_total: "1"});

const others = [
  request("page", "Approve the new start page", [field("ok", "Is this the start page that you want?", "approval")], {summary: {task_key: "EX-18", created_at: minutesAgo(130), requester: "Page builder"}}),
  request("limit", "How many projects may one window show at the same time before the list is split into pages?", [field("count", "How many?", "text")], {summary: {project_id: "beta", task_key: "HL-204", created_at: minutesAgo(60 * 27)}}),
];

const server = [choice("region", "Region", ["Europe", "North America", "Asia"]), choice("size", "Size", ["Small", "Large"]),
  choice("log", "Who may log in?", ["Ana", "The build agent", "Everyone in the team"], {multiple: true, allow_custom: true}), field("window", "Backup window", "text"), field("extra", "Anything else that the host needs to know?", "text", {required: false})];

const review = request("review", "Look over the new start page before it goes live", [field("fine", "Can this go live?", "approval")], {
  description: "The colors follow the approved picture. The menu moved to the left, so that it stays in reach on a phone.", protected: true, target: {manifest_id: "man-1", attachment_id: "att-start-page.png", sha256: digest("start-page.png")},
  summary: {purpose: "review", requester: "Page builder", task_key: "EX-18", created_at: minutesAgo(35)}, task_title: "New start page", files: [file("start-page.png")], file_totals: {submitted: "3", earlier_request: "2", earlier_review: "0"},
  lists: {submitted: [file("start-page.png"), file("notes.pdf", {size: "1204300"}), file("menu.png", {size: "8020"})],
    earlier_request: [file("start-page.png", {version: "8838", size: "23100", sha256: digest("old"), form_revision: "729", recorded_at: minutesAgo(3000)}), file("start-page.png", {version: null, sha256: null, size: null, kept: false, form_revision: "728", recorded_at: minutesAgo(9000)})], earlier_review: []},
});

const saved = [
  answer("ans-3", [{field_id: "day", choice_ids: ["opt-day-1"]}, {field_id: "plan", files: [{id: "obj-1", display_name: "plan.pdf", size: "48200", sha256: digest("plan")}]}], {explanation: "Keep Thursday free.", created_at: minutesAgo(1600),
    recipients: [receiver(1, "Painter", "acknowledged"), receiver(2, "Tester", "saved_for_pickup"), receiver(3, "Release helper", "queued")], recipient_total: "24"}),
  answer("ans-2", [{field_id: "tests", result: "not_checked"}], {complete: false, form_revision: "730", explanation: "The test computer was off.", created_at: minutesAgo(4000), recipients: [receiver(1, "Painter", "failed")], recipient_total: "1"}),
  answer("ans-0", [{field_id: "old", text: "Whenever it is ready."}], {form: "not_kept", form_revision: "702", created_at: minutesAgo(9000)}),
];
const answered = request("done", "Which release date?", [dates, field("plan", "The plan of the week", "file", {required: false})], {description: "Both days fit the plan.", summary: {status: "answered", created_at: minutesAgo(9100)}, answers: saved, every: saved, answer_total: "3", formsBefore: {730: [field("tests", "Did the tests pass?", "check")]},
  receivers: {"ans-3": Array.from({length: 24}, (_, at) => receiver(at + 1, `Helper ${at + 1}`, at % 3 ? "queued" : "acknowledged"))}});

const tickets = () => [ticket(41, "Write down how a backup is restored"), ticket(38, "Choose the pictures for the start page", {status_name: "Queued", status_category: "queued"}), ticket(12, "Check the invoice of the host", {project_id: "beta", key: "HL-12", status_name: "Blocked", status_category: "blocked"})];
const clone = value => structuredClone(value);

/** Each state: what the server has, and what to press until it shows. */
export const states = {
  choice: {given: () => clone({requests: [release(), ...others], tickets: tickets()}), steps: async bench => { await bench.press('request:["alpha","req-day"]'); await bench.press("field:day:opt-day-1"); }},
  form: {given: () => clone({requests: [request("server", "Set up the test server", server, {description: "Two offers fit. I need these answers before I can order one.", summary: {task_key: "EX-30", blocking: true}}), ...others], tickets: tickets()}), steps: async bench => {
    await bench.press('request:["alpha","req-server"]');
    for (const key of ["field:region:opt-region-0", "field:size:opt-size-0", "field:log:opt-log-0", "field:log:opt-log-1"]) await bench.press(key);
  }},
  review: {given: () => clone({requests: [review, release(), ...others], tickets: tickets()}), steps: async bench => { await bench.press('request:["alpha","req-review"]'); await bench.tab.until("the picture", () => document.querySelector(".ask-picture.clear")); await bench.press("file:earlier_request"); await bench.tab.until("the earlier files", () => document.querySelector(".ask-files")); }},
  answered: {given: () => clone({requests: [answered, ...others], tickets: tickets()}), steps: async bench => { await bench.press("status:answered"); await bench.press('request:["alpha","req-done"]'); await bench.tab.until("the answers", () => document.querySelectorAll(".ask-answer").length === 3); }},
  tickets: {given: () => clone({requests: [release(), ...others], tickets: tickets()}), steps: bench => bench.press("segment:tickets")},
};

const canceled = request("off", "Which color for the button?", [choice("color", "Which color for the button?", ["Green", "Blue"])], {summary: {status: "canceled"}});

/** States that are not in the pictures of the review, and have to be as clean. */
export const rarer = {
  list: {given: () => clone({requests: [release(), ...others], tickets: tickets()}), steps: async () => {}},
  empty: {given: () => ({}), steps: async () => {}},
  question: {given: states.form.given, steps: async bench => { await states.form.steps(bench); await bench.press("action:question"); await bench.write("note", "Which of the two is cheaper in the second year?"); }},
  missing: {given: states.form.given, steps: async bench => { await states.form.steps(bench); await bench.press("action:note"); await bench.press("action:answer"); }},
  recorded: {given: states.choice.given, steps: async bench => { await bench.press("status:all"); await states.choice.steps(bench); await bench.press("action:answer"); await bench.tab.until("the receipt", () => window.page.pane.detail?.summary.status === "answered" && document.querySelector(".ask-receipt")); }},
  asked: {given: states.form.given, steps: async bench => { await rarer.question.steps(bench); await bench.press("action:clarification"); await bench.tab.until("the receipt", () => document.querySelector(".ask-receipt")); }},
  submitted: {given: states.review.given, steps: async bench => { await bench.press('request:["alpha","req-review"]'); await bench.press("file:submitted"); await bench.tab.until("the files", () => document.querySelectorAll(".ask-files li").length === 3); }},
  canceled: {given: () => clone({requests: [canceled, ...others]}), how: {start: {project: "alpha", id: "req-off"}}, steps: async () => {}},
  search: {given: states.choice.given, steps: async bench => { await bench.write("search", "lantern"); await bench.tab.until("no match", () => /No request matches/.test(document.querySelector(".ask-list").innerText)); }},
};

if (import.meta.main) test("the made-up requests cover the five main states", () => assert.deepEqual(Object.keys(states), ["choice", "form", "review", "answered", "tickets"]));
