import {test} from "node:test";
import assert from "node:assert/strict";
import {createInstruction, workspaceBindInstruction} from "./project-guidance.js";
import {openPage, press, skip} from "./testing/owner-browser.js";

const id = "239030b9-7af9-4e92-9b11-7fb06b83f6cb";
const origin = "https://example.test";
test("setup instructions preserve fresh and uncertain MCP command rules and exact arguments", () => {
  const create = createInstruction({name: " Test ", key_prefix: " tt ", root_path: "private", project_id: id}, origin);
  const bind = workspaceBindInstruction(id, origin);
  for (const text of [create, bind]) {
    assert.match(text, /omit `command_id`/i);
    assert.match(text, /project_resolve/);
    assert.match(text, /Never repeat `project_create`/);
  }
  assert.match(create, /command_status/);
  assert.deepEqual(JSON.parse(create.split("\n")[3]), {name:"Test", key_prefix:"TT"});
  assert.deepEqual(JSON.parse(bind.split("\n")[3]), {project_id:id});
  assert.throws(() => workspaceBindInstruction("invalid", origin));
  assert.throws(() => createInstruction({}, origin));
});

test("Chromium presents copyable project guidance without submitting a command", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await press(tab, "Settings");
  await press(tab, "New project");
  await tab.run(() => { document.querySelector('dialog input[name="name"]').value = "Studio"; });
  await press(tab, "Copy project creation instructions");
  const text = await tab.run(() => document.querySelector("dialog textarea[readonly]").value);
  assert.match(text, /"name":"Studio"/);
  assert.match(text, /command_status/);
  await press(tab, "Close");
  await press(tab, "Settings");
  await press(tab, "Project settings");
  await press(tab, "Workspace");
  await press(tab, "Copy workspace binding instructions");
  // The synthetic fixture ID isn't a UUID. Never offer a bind for an invalid scope.
  assert.match(await tab.run(() => document.querySelector("dialog[open]").innerText), /valid project ID/);
  assert.deepEqual(sent, []);
});
