import assert from "node:assert/strict";
import {test} from "node:test";
import {agent, computer, skip, useBench} from "./workspace-agents-bench.test.js";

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
