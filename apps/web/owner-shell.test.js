import assert from "node:assert/strict";
import {test} from "node:test";
import {installDom} from "./testing/fake-dom.js";
import {preferences, streams, Updates} from "./owner-updates.js";

installDom();
const {matchingProjects, shortcut} = await import("./owner-shell.js");

test("project switcher ignores archived projects and searches names and prefixes", () => {
  const rows = [{name: "North", key_prefix: "SUN"}, {name: "South", archived: true}];
  assert.deepEqual(matchingProjects(rows, "sun"), [rows[0]]);
  assert.deepEqual(matchingProjects(rows, "south"), []);
});

test("workspace shortcuts work with either modifier", () => {
  for (const modifier of ["metaKey", "ctrlKey"]) {
    assert.equal(shortcut({[modifier]: true, key: "K"}), "switch");
    assert.equal(shortcut({[modifier]: true, key: "n"}), "capture");
    assert.equal(shortcut({[modifier]: true, key: "f"}), "search");
  }
  assert.equal(shortcut({key: "n"}), null);
});

test("appearance persists only the closed set of display options", () => {
  assert.deepEqual(streams, ["testing", "nightly"]);
  assert.deepEqual(preferences({theme: "dark", stream: "nightly", scale: "110%", body: "private"}),
    {theme: "dark", stream: "nightly", scale: "110%"});
  assert.deepEqual(preferences({theme: "unknown", stream: "unknown", scale: -1}), preferences());
});

test("update actions use the advertised host stream hook", async () => {
  const sent = [];
  window.__checklistHost = {capabilities: ["host_update_status", "host_update_action"], request(name, args) {
    sent.push([name, args]);
    return {update: {stream: "nightly", state: "up_to_date", current_version: "1"}};
  }};
  const updates = Object.create(Updates.prototype);
  updates.prefs = preferences();
  assert.equal(await updates.check({action: "switch_stream", stream: "nightly"}), "up to date · 1");
  assert.equal(sent[0][0], "host_update_action");
  assert.equal(JSON.parse(sent[0][1].action).stream, "nightly");
  delete window.__checklistHost;
});
