import assert from "node:assert/strict";
import {test} from "node:test";
import {answer, choice, digest, field, receiver, request, skip, useBench} from "./needs-you-bench.test.js";
import {states} from "./needs-you-states.test.js";
import {withForms} from "./needs-you-reads.js";

let bench, tab, state;
useBench(given => { ({bench, tab, state} = given); });
const grants = ["*"];

test("Chromium uses only the saved choice label and reports each delivery", {skip}, async () => {
  const old = choice("color", "Earlier color", ["Green"]), current = choice("color", "Current color", ["Red"]);
  const saved = answer("saved", [{field_id: "color", choice_ids: ["opt-color-0"]}], {
    form_revision: "730", recipients: [receiver(1, "Jo", "acknowledged")], recipient_total: "1"});
  await bench.open({requests: [request("color", "Choose a color", [current],
    {answers: [saved], answer_total: "1", formsBefore: {730: [old]}})]}, {grants});
  await bench.press("answers");
  const [text] = await bench.text(".ask-answer");
  assert.match(text, /Earlier color.*Green.*Jo.*acknowledged/i);
  assert.doesNotMatch(text, /Red|Current color/);
  const duplicate = {revision: "730", fields: [current]};
  assert.equal(withForms([saved], [duplicate, duplicate])[0].fields, null);
  assert.equal(withForms([saved], [{...duplicate, revision: "731"}])[0].fields, null);
});

async function openReview() {
  const [one] = states.review.given().requests;
  one.actions = ["answer"];
  await bench.open({requests: [one]}, {grants});
  await tab.until("current picture", () => document.querySelector(".ask-picture.clear"));
  return one;
}

test("Chromium opens Quick Look with Space and plays, pauses and scrubs a comparison without inspecting an old image", {skip}, async () => {
  await openReview();
  await tab.run(() => document.querySelector(".ask-look").focus());
  await bench.key(" ");
  await tab.until("viewer", () => document.querySelector("dialog canvas"));
  await bench.press("viewer:close");
  await tab.until("closed", () => !document.querySelector(".ask-viewer"));
  await bench.press("file:compare");
  await tab.until("two candidates", () => document.querySelectorAll("dialog canvas").length === 2);
  await tab.run(() => {
    const controls = document.querySelector("dialog details");
    controls.open = true;
    const columns = controls.querySelector("input");
    columns.value = 2;
    columns.dispatchEvent(new Event("input", {bubbles: true}));
  });
  await tab.until("valid grid", () => document.querySelector("dialog output")?.innerText === "1 of 2");
  await tab.run(() => document.querySelector("dialog details button").click());
  await tab.until("next frame", () => document.querySelector("dialog output").innerText === "2 of 2");
  const result = await tab.run(() => {
    const play = document.querySelector("dialog details button"), pause = play.textContent;
    play.click();
    const slider = document.querySelector("dialog [type=range]");
    slider.value = "1";
    slider.dispatchEvent(new Event("input", {bubbles: true}));
    const canvas = document.querySelector("dialog canvas"), image = document.querySelector("dialog img");
    const inspect = [...document.querySelectorAll("dialog button")].filter(b => b.textContent.startsWith("I inspected"));
    inspect[0].click();
    return [pause, play.textContent, document.querySelector("dialog output").innerText, image.naturalWidth / canvas.width,
      getComputedStyle(image).display, inspect.length, window.page.pane.draft.values.inspected];
  });
  assert.deepEqual(result, ["Pause", "Play", "1 of 2", 2, "none", 1, ["att-start-page.png"]]);
  await bench.press("viewer:close");
  await tab.until("released", () => !document.querySelector("canvas"));
});

test("Chromium checks review revision and exact manifest before sending inspected evidence", {skip}, async () => {
  const one = await openReview();
  await tab.run(({identity, target}) => {
    const real = window.fetch, scope = {project_id: "alpha", task_id: "tick-1"};
    window.revision = 906;
    window.queryUrls = [];
    window.fetch = (url, init) => {
      if (!String(url).includes("/v1/queries/")) return real(url, init);
      window.queryUrls.push(String(url));
      const data = String(url).includes("human_request_get") ? {...scope, id: "req-review", state: "pending",
        revision: window.revision, form_revision: 731, form_identity: identity, target_manifest_id: "man-1", review_request_id: "r",
        target_attachment_id: target.attachment_id, target_sha256: target.sha256} :
        {project_id: "alpha", task: {id: "tick-1", project_id: "alpha", revision: 10}, direction_cursor: "cursor",
          open_review_requests: [{id: "r", manifest_id: "man-1", gate: "human_approval", state: "human_pending", revision: 3}],
          collections: {manifests: [{...scope, id: "man-1", digest: "a".repeat(64)}]}};
      return Promise.resolve(Response.json({data}));
    };
  }, {identity: one.form_identity, target: one.target});
  await tab.run(() => document.querySelector(".owner-check input").click());
  await bench.press("field:fine:approved");
  await bench.press("action:answer");
  await tab.until("stale review", () => window.said.some(t => t.includes("review changed")));
  assert.equal(state.commands.length, 0);
  await tab.run(() => { window.revision = 907; });
  await bench.press("action:answer");
  await tab.until("sent", () => document.querySelector(".ask-empty"));
  const [{args}] = state.commands;
  assert.ok((await tab.run(() => window.queryUrls)).includes("/v1/queries/human_request_get?project_id=alpha&request_id=req-review"));
  assert.deepEqual(args.inspected_evidence, [{attachment_id: "att-start-page.png", object_version: 8841, sha256: digest("start-page.png")}]);
  assert.deepEqual([args.expected_task_revision, args.review_request_id, args.expected_review_request_revision,
    args.target_manifest_id, args.target_manifest_sha256, args.direction_cursor], [10, "r", 3, "man-1", "a".repeat(64), "cursor"]);
});

test("Chromium offers an external reference only on a capable host and relinks its exact revision", {skip}, async () => {
  await bench.open({requests: [request("proof", "Show proof", [field("proof", "Picture", "file")])]}, {grants});
  assert.doesNotMatch((await bench.text(".ask-files")).join(), /Link external/);
  await tab.run(() => {
    window.checklistDesktop = {capabilities: {capabilities: ["attachment_reference_save"]}, async request(method, scope) {
      window.asked.push([method, scope]);
      const revision = (scope.expected_revision ?? 0) + 1;
      return {...scope, kind: "file", id: "ref", revision, name: "file" + revision, sha256: String(revision).repeat(64)};
    }};
    window.page.pane.draw();
  });
  for (const [label, name] of [["Link external", "file1"], ["Relink", "file2"]]) {
    await tab.run(text => [...document.querySelectorAll(".ask-files button")].find(b => b.textContent.startsWith(text)).click(), label);
    await tab.until("linked", text => document.querySelector(".ask-files").innerText.includes(text), name);
  }
  const [, scope] = await tab.run(() => window.asked.at(-1));
  assert.deepEqual([scope.attachment_id, scope.expected_revision, scope.request.request_id], ["ref", 1, "req-proof"]);
  await bench.press("action:answer");
  await tab.until("sent", () => document.querySelector(".ask-empty"));
  assert.deepEqual(state.commands[0].args.files, [{file_request_id: "proof",
    reference_refs: [{attachment_id: "ref", revision: 2, sha256: "2".repeat(64)}]}]);
});
