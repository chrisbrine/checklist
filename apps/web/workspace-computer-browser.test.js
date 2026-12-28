import assert from "node:assert/strict";
import {test} from "node:test";
import {agent, computer, received, skip, useBench} from "./workspace-agents-bench.test.js";

let bench, tab;
useBench(given => { ({bench, tab} = given); });

test("switching between two sessions on one computer invalidates the previous control", {skip}, async () => {
  const machine = "b".repeat(64);
  const sessions = ["one", "two"].map(id => agent(id, {machine_id: machine}));
  await bench.open("agents", {computers: [computer(machine, "Mill", sessions)]});
  await bench.press('session:["alpha","one"]');
  await bench.press("session:details");
  await tab.run(() => { window.oldControl = document.querySelector(".computer-changes .danger"); });
  await bench.press('session:["alpha","two"]');
  await bench.press("session:details");
  await tab.run(() => window.oldControl.click());
  assert.deepEqual(await bench.asked(), []);
  await bench.pressWords("Revoke computer…", "#detail");
  assert.deepEqual(await bench.asked(), [["computer", "revoke", {project: "alpha", machine, session: "two"}]]);
});

test("archived sessions keep history and lose all note and computer controls until restored", {skip}, async () => {
  const machine = "b".repeat(64);
  await bench.open("agents", {computers: [computer(machine, "Mill", [agent("one", {machine_id: machine})])], received: [
    received("a", {task_id: "t1", task_key: "HL-1", task_title: "Paint the pier", status_category: "active"}),
  ]});
  await bench.press('session:["alpha","one"]');
  await tab.until("the notes", () => document.querySelector(".note-group"));
  await bench.press("session:details");
  const actions = () => tab.run(() => [...document.querySelectorAll("#detail button")]
    .filter(node => node.textContent === "Send note" || node.closest(".computer-changes")).length);
  const count = await actions();
  assert.equal(count, 5);
  await tab.run(() => {
    window.oldSend = document.querySelector('[data-key="session:send"]');
    window.app.state.projects.find(row => row.id === "alpha").archived = true;
    return window.page.applyGrants();
  });
  await tab.run(() => window.oldSend.click());
  assert.equal(await actions(), 0);
  assert.deepEqual(await bench.asked(), []);
  assert.deepEqual(await bench.text(".note-preview"), ["The text of note a."]);
  await tab.run(() => {
    window.app.state.projects.find(row => row.id === "alpha").archived = false;
    return window.page.applyGrants();
  });
  assert.equal(await actions(), count);
});
