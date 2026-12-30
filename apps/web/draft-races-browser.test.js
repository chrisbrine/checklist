import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {field, request, skip as needsSkip, useBench} from "./needs-you-bench.test.js";
import {openPage, skip} from "./testing/owner-browser.js";

const bridge = readFileSync(new URL("../desktop/src/drafts.js", import.meta.url), "utf8");

// Run the shipped adapter with a controlled native reply queue.
async function installDrafts(tab, snapshot) {
  await tab.send("Runtime.evaluate", {expression: "(() => {" + bridge + "})()"});
  await tab.run(initial => {
    const saved = window.saved = initial;
    window.reads = 0;
    window.calls = [];
    const staleChoice = (resolve, version) => resolve !== undefined &&
      (resolve !== saved.generation || version !== saved.draftVersion);
    window.place = async raw => {
      const {text, draftVersion, resolve, clear} = JSON.parse(raw.slice("draft:".length));
      if (text === null) {
        window.reads++;
        return structuredClone(saved);
      }
      calls.push([text, draftVersion, resolve, ...(clear ? ["clear"] : [])]);
      if (staleChoice(resolve, draftVersion)) return {...structuredClone(saved), conflict: true};
      if (draftVersion === saved.draftVersion && (!clear || saved.text === text)) {
        if (resolve !== undefined) saved.alternatives = {};
        saved.text = clear ? null : text || null;
        saved.draftVersion = String(Number(draftVersion) + 1);
        return structuredClone(saved);
      }
      if (text && !clear) {
        saved.alternatives.B = text;
        saved.generation = String(Number(saved.generation) + 1);
      }
      return {...structuredClone(saved), conflict: true};
    };
  }, snapshot);
}

const winning = {text: "A", draftVersion: "1", alternatives: {}, generation: "0"};

async function openDraft(t) {
  const {tab} = await openPage(t, "tickets");
  await installDrafts(tab, winning);
  await tab.run(async () => {
    const {draftEvents, draftWarning, confirmDrafts} = await import("./owner-drafts.js");
    const key = ["project", "request", "1", "field"];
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
      const confirm = text => confirmDrafts({snapshot: [[key, text]]});
      return {currentTarget, warning, input, confirm, ready: events.focus({currentTarget})};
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

test("Chromium chains rapid local edits and clears only their confirmed revision", {skip}, async t => {
  const tab = await openDraft(t);
  const result = await tab.run(async () => {
    const field = openField();
    await field.ready;
    field.input("AB");
    field.input("ABC");
    field.confirm("ABC");
    await field.input("D");
    const reopened = openField();
    await reopened.ready;
    return {calls, value: reopened.currentTarget.value, saved};
  });
  assert.deepEqual(result.calls, [["AB", "1", null], ["ABC", "2", null], ["ABC", "3", null, "clear"], ["D", "4", null]]);
  assert.deepEqual(result.saved, {...winning, text: "D", draftVersion: "5"});
  assert.equal(result.value, "D");
});

test("Chromium keeps programmatic edits and a confirmation behind a delayed choice on their original revision", {skip}, async t => {
  const tab = await openDraft(t);
  const result = await tab.run(async () => {
    const field = openField();
    await field.ready;
    Object.assign(saved, {text: "A2", draftVersion: "2"});
    await field.input("B");
    field.warning.querySelector("button").click();
    field.confirm("A2");
    field.input("C");
    await field.input("CD");
    return {calls, value: field.currentTarget.value, saved};
  });
  assert.deepEqual(result.calls, [["B", "1", null], ["A2", "2", "1"], ["A2", "1", null, "clear"], ["C", "1", null], ["CD", "1", null]]);
  assert.deepEqual(result.saved, {text: "A2", draftVersion: "3", generation: "3", alternatives: {B: "CD"}});
  assert.equal(result.value, "CD");
});

test("Chromium retains the erased alternative when an earlier send confirms during resolution", {skip}, async t => {
  const tab = await openDraft(t);
  const result = await tab.run(async () => {
    const draft = openField();
    await draft.ready;
    Object.assign(saved, {text: "A2", draftVersion: "2"});
    await draft.input("B");
    draft.warning.querySelector("button").click();
    draft.input("");
    draft.confirm("earlier message");
    const reopened = openField();
    await reopened.ready;
    return {calls, saved, value: reopened.currentTarget.value};
  });
  assert.deepEqual(result.saved, {text: "A2", draftVersion: "3", generation: "2", alternatives: {B: "B"}});
  assert.deepEqual(result.calls, [["B", "1", null], ["A2", "2", "1"], ["B", "1", null], ["", "1", null], ["earlier message", "1", null, "clear"]]);
  assert.equal(result.value, "A2");
});

let bench, tab;
useBench(setup => { ({bench, tab} = setup); });

async function openRequest(snapshot, key, delay = false) {
  const question = field("q", "Which day?", "text");
  await bench.open({requests: [request("day", "Preferred day", [question])]}, {grants: ["*"]});
  await installDrafts(tab, snapshot);
  await tab.send("Emulation.setFocusEmulationEnabled", {enabled: true});
  await tab.run(hold => {
    window.page.draw();
    if (!hold) return;
    const send = window.place;
    window.gate = Promise.withResolvers();
    window.place = async raw => {
      const reply = await send(raw);
      await gate.promise;
      return reply;
    };
  }, delay);
  if (key === "note") await bench.press("action:note");
  else await tab.run(() => document.querySelector('[data-key="field:q:text"]').focus());
  await tab.until("focus read", () => reads === 1);
  assert.equal(await bench.focused(), key);
}

async function typeAndErase() {
  await tab.send("Input.insertText", {text: "B"});
  await backspace();
}

async function backspace() {
  for (const type of ["keyDown", "keyUp"]) {
    await tab.send("Input.dispatchKeyEvent", {type, key: "Backspace", code: "Backspace", windowsVirtualKeyCode: 8});
  }
  assert.equal(await tab.run(() => document.activeElement.value), "");
}

async function values(key) {
  return tab.run(name => {
    const control = document.querySelector('[data-key="' + name + '"]');
    const draft = page.pane.draft;
    return [name === "note" ? draft.note : draft.text("q"), control.value, saved.text];
  }, key);
}

test("Needs You discards a superseded focus read even before the first edit", {skip: needsSkip}, async () => {
  const key = "field:q:text";
  await openRequest(winning, key, true);
  await tab.run(async () => {
    await page.more();
    gate.resolve();
  });
  await tab.until("discarded read", async () => !(await import("./owner-drafts.js")).draftStorageBusy());
  assert.deepEqual(await values(key), ["", "", "A"]);
  await tab.run(() => {
    const control = document.activeElement;
    control.blur();
    control.focus();
  });
  await tab.until("fresh read", () => reads === 2 && document.activeElement.value === "A");
  assert.deepEqual(await values(key), ["A", "A", "A"]);
});

test("Needs You keeps A and B through a passive redraw, delayed focus read and Backspace", {skip: needsSkip}, async () => {
  const key = "field:q:text";
  await openRequest(winning, key, true);
  assert.equal(await tab.run(async () => {
    const before = document.activeElement;
    await page.more();
    return before === document.activeElement && Object.hasOwn(before, "value");
  }), true);
  await typeAndErase();
  await tab.run(() => gate.resolve());
  await tab.until("both writes", () => calls.length === 2);
  assert.deepEqual(await tab.run(() => calls), [["B", "0", null], ["", "0", null]]);
  assert.equal(await tab.run(async () => {
    const control = document.activeElement;
    control.blur();
    control.focus();
    await new Promise(done => setTimeout(done, 0));
    return reads;
  }), 1, "redrawing the edited field must not reset its edit count");
  assert.deepEqual(await values(key), ["", "", "A"]);
  await openRequest(await tab.run(() => saved), key);
  assert.deepEqual(await compareDrafts(), ["A", "B"]);
});

async function chooseDraft(key, choice, erase, delay) {
  await openRequest({...winning, draftVersion: "0", text: null}, key);
  await tab.run(next => Object.assign(saved, next), winning);
  if (erase) await typeAndErase();
  else await tab.send("Input.insertText", {text: "B"});
  await tab.until("conflicting edit", count => calls.length === count && Boolean(document.querySelector("[data-draft-warning] button")), erase ? 2 : 1);
  await tab.run(({label, delay}) => {
    if (delay) {
      const send = window.place;
      window.gate = Promise.withResolvers();
      window.place = async raw => {
        const reply = await send(raw);
        await gate.promise;
        return reply;
      };
    }
    const buttons = [...document.querySelectorAll("[data-draft-warning] button")];
    const choice = buttons.find(button => button.textContent === label);
    choice.closest("details").open = true;
    choice.focus();
    choice.click();
  }, {label: choice, delay});
}

async function compareDrafts() {
  return tab.run(() => [...document.querySelectorAll("[data-draft-warning] pre")].map(p => p.textContent));
}

async function raceChoice(key, choice, wanted, edit) {
  await chooseDraft(key, choice, false, true);
  await tab.until("accepted choice", () => saved.draftVersion === "2");
  await tab.run(async name => {
    const control = document.querySelector('[data-key="' + name + '"]');
    control.focus();
    await page.more();
    control.select();
  }, key);
  if (edit) await tab.send("Input.insertText", {text: edit});
  else await backspace();
  assert.deepEqual(await values(key), [edit, edit, wanted]);
  await tab.run(() => gate.resolve());
  await tab.until("queued write", text => calls.at(-1)?.[0] === text, edit);
  const other = edit || (wanted === "A" ? "B" : "A");
  const writes = [["B", "0", null], [wanted, "1", "1"]];
  if (!edit) writes.push([other, "0", null]);
  writes.push([edit, "0", null]);
  assert.deepEqual(await tab.run(() => calls), writes);
  assert.deepEqual(await values(key), [edit, edit, wanted]);
  assert.deepEqual(await compareDrafts(), [wanted, other]);
  const snapshot = await tab.run(() => saved);
  assert.deepEqual(snapshot, {text: wanted, draftVersion: "2", alternatives: {B: other}, generation: "2"});
  await openRequest(snapshot, key);
  assert.deepEqual(await values(key), [wanted, wanted, wanted]);
  assert.deepEqual(await compareDrafts(), [wanted, other]);
  assert.deepEqual(await tab.run(() => calls), []);
}

for (const key of ["field:q:text", "note"]) {
  for (const [choice, wanted] of [["Keep saved draft", "A"], ["Keep this edit", "B"]]) {
    for (const edit of ["", "replacement"]) {
      test("Needs You " + key + " protects " + (edit || "Backspace") + " during " + choice, {skip: needsSkip},
        () => raceChoice(key, choice, wanted, edit));
    }
    test("Needs You " + key + " applies " + choice + " once and reopens the chosen text", {skip: needsSkip}, async () => {
      for (const erase of [false, true]) {
        await chooseDraft(key, choice, erase, false);
        await tab.until("resolution", () => !document.querySelector("[data-draft-warning] button"));
        assert.deepEqual(await values(key), [wanted, wanted, wanted]);
        const writes = [["B", "0", null]];
        if (erase) writes.push(["", "0", null]);
        assert.deepEqual(await tab.run(() => calls), [...writes, [wanted, "1", "1"]]);
        await openRequest(await tab.run(() => saved), key);
        assert.deepEqual(await values(key), [wanted, wanted, wanted]);
        assert.deepEqual(await tab.run(() => calls), []);
      }
    });
  }
}
