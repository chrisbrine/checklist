import assert from "node:assert/strict";
import {test} from "node:test";
import {captureFields, restoreFields} from "./desktop-capture.js";
import {floating, rememberRoute, shortcutValue, supported, verifyWorkspace} from "./desktop-workspace.js";

test("desktop-only controls stay hidden on the Web and capture never replaces the workspace route", async () => {
  const places = [];
  const capabilities = {capabilities: ["workspaces", "desktop_settings"]};
  const request = async (_, {place}) => { places.push(place); return {cancelled: true}; };
  globalThis.window = {};
  try {
    assert.equal(supported("desktop_settings"), false);
    rememberRoute("#project=web");
    window.checklistDesktop = {capabilities, request};
    assert.ok(supported("desktop_settings"));
    rememberRoute("#project=two%20words&tab=epics");
    capabilities.place = "capture";
    assert.ok(floating());
    rememberRoute("#project=capture");
    assert.deepEqual(places, ['window:route:{"project":"two words","tab":"epics"}']);
    assert.equal(await verifyWorkspace("A"), "No folder selected.");
    window.checklistDesktop.request = async () => ({verified: false, label: "private"});
    assert.doesNotMatch(await verifyWorkspace("A"), /private/);
  } finally { delete globalThis.window; }
});

test("shortcut recorder uses physical letters, canonical modifier order and rejects unmodified keys", () => {
  assert.equal(shortcutValue({code: "KeyN", ctrlKey: true, altKey: true, metaKey: true}), "Control+Alt+Meta+N");
  assert.equal(shortcutValue({code: "KeyZ", shiftKey: true, ctrlKey: true}), "Control+Shift+Z");
  assert.equal(shortcutValue({code: "KeyX", shiftKey: true}), null);
  assert.equal(shortcutValue({code: "Digit0", metaKey: true}), null);
});

test("draft restore refuses stale project scope and never serializes file selections", () => {
  const project = {name: "project", value: "a", options: [{value: "a"}]};
  const title = {name: "title", value: "unsent"};
  const files = {name: "files", type: "file", value: "private"};
  const elements = [project, title, files];
  elements.namedItem = name => elements.find(row => row.name === name);
  const saved = captureFields({elements});
  assert.deepEqual(JSON.parse(saved), {project: "a", title: "unsent"});
  title.value = "current";
  assert.equal(restoreFields({elements}, '{"project":"revoked","title":"other"}'), false);
  assert.equal(title.value, "current");
  assert.equal(restoreFields({elements}, saved), true);
  assert.equal(title.value, "unsent");
});
