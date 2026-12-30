import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {openPage, skip} from "./testing/owner-browser.js";

const bridge = readFileSync(new URL("../desktop/src/drafts.js", import.meta.url), "utf8");

// Run the shipped adapter with a controlled native reply queue. A has already saved.
async function openDraft(t) {
  const {tab} = await openPage(t, "tickets");
  await tab.send("Runtime.evaluate", {expression: "(() => {" + bridge + "})()"});
  await tab.run(async () => {
    const {draftEvents, draftWarning} = await import("./owner-drafts.js");
    const key = ["project", "request", "1", "field"];
    const saved = window.saved = {text: "A", draftVersion: "1", alternatives: {}, generation: "0"};
    window.calls = [];
    window.place = async raw => {
      const {text, draftVersion, resolve} = JSON.parse(raw.slice("draft:".length));
      if (text === null) return structuredClone(saved);
      calls.push([text, draftVersion, resolve]);
      if (resolve !== undefined && resolve !== saved.generation) return {...structuredClone(saved), conflict: true};
      if (draftVersion === saved.draftVersion) {
        saved.text = text;
        saved.draftVersion = String(Number(draftVersion) + 1);
        return structuredClone(saved);
      }
      if (text) {
        saved.alternatives.B = text;
        saved.generation = String(Number(saved.generation) + 1);
      }
      return {...structuredClone(saved), conflict: true};
    };
    window.openField = () => {
      const currentTarget = document.createElement("textarea");
      currentTarget.dataset.draftKey = JSON.stringify(key);
      const warning = draftWarning(key);
      document.body.replaceChildren(currentTarget, warning);
      const events = draftEvents(key, () => currentTarget.value, text => { currentTarget.value = text; });
      const input = text => {
        currentTarget.value = text;
        return events.input({currentTarget});
      };
      return {currentTarget, warning, input, ready: events.focus({currentTarget})};
    };
  });
  return tab;
}

test("Chromium keeps both drafts when typing and Backspace race a delayed focus read", {skip}, async t => {
  const tab = await openDraft(t);
  const result = await tab.run(async () => {
    const read = Promise.withResolvers();
    const started = Promise.withResolvers();
    const send = window.place;
    window.place = async raw => {
      const reply = await send(raw);
      started.resolve();
      await read.promise;
      return reply;
    };
    const field = openField();
    await started.promise;
    const typed = field.input("B");
    const erased = field.input("");
    read.resolve();
    await Promise.all([field.ready, typed, erased]);
    const reopened = openField();
    await reopened.ready;
    return {calls, value: field.currentTarget.value, choices: [...reopened.warning.querySelectorAll("pre")].map(p => p.textContent)};
  });
  assert.deepEqual(result, {calls: [["B", "0", null], ["", "0", null]], value: "", choices: ["A", "B"]});
});

test("Chromium rejects a stale B1 choice queued behind the same view's pending B2 edit", {skip}, async t => {
  const tab = await openDraft(t);
  const result = await tab.run(async () => {
    const field = openField();
    await field.ready;
    Object.assign(saved, {text: "New A", draftVersion: "2"});
    await field.input("B1");
    const writing = Promise.withResolvers();
    const release = Promise.withResolvers();
    const send = window.place;
    window.place = async raw => {
      writing.resolve();
      await release.promise;
      return send(raw);
    };
    const pending = field.input("B2");
    await writing.promise;
    field.warning.querySelectorAll("button")[1].click();
    release.resolve();
    await pending;
    const reopened = openField();
    await reopened.ready;
    return {calls, value: field.currentTarget.value, choices: [...reopened.warning.querySelectorAll("pre")].map(p => p.textContent)};
  });
  assert.deepEqual(result, {calls: [["B1", "1", null], ["B2", "1", null], ["B1", "2", "1"]], value: "B2", choices: ["New A", "B2"]});
});
