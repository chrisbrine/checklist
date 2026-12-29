/* No key is ever lost: the page ends after each single one, and the desktop app has it and every one before. The draft of the scripted app lives in this process,
 * and the message of the page arrives there before the call that sends it returns. */
import assert from "node:assert/strict";
import {test} from "node:test";
import {ScriptedApp, ready} from "./needs-you-app.test.js";
import {skip, useBench} from "./needs-you-bench.test.js";
import {wait} from "./testing/browser.js";

const server = 'request:["alpha","req-server"]', backup = "field:window:text";
let bench, tab;
useBench(given => { ({bench, tab} = given); });

/** Ends the process of the page without a warning. */
async function crash() {
  const gone = new Promise(done => tab.socket.addEventListener("message", function hear({data}) {
    if (JSON.parse(data).method !== "Inspector.targetCrashed") return;
    tab.socket.removeEventListener("message", hear);
    done();
  }));
  tab.socket.send(JSON.stringify({id: 1e9, method: "Page.crash"}));
  await gone;
}

/** Types one key as a keyboard does, and leaves the page as soon as it took the key. */
async function typeAndLeave(key, text) {
  await tab.send("Input.dispatchKeyEvent", {type: "keyDown", key, text: key, windowsVirtualKeyCode: key.toUpperCase().charCodeAt(0)});
  await tab.until("the key", wanted => document.activeElement.value === wanted, text);
}

/** Types one key and freezes the page for good in the same task: no timer, no promise and no later event of it ever runs, however long this waits. Then its
 * process is killed. */
async function typeAndKill(key, text, desk) {
  const work = letter => { document.execCommand("insertText", false, letter); for (;;); };
  tab.socket.send(JSON.stringify({id: 1e9 + 1, method: "Runtime.evaluate", params: {expression: `(${work})(${JSON.stringify(key)})`}}));
  for (let tries = 0; tries < 300 && desk.fields.window?.value !== text; tries += 1) await wait(10);
  await crash();
}

for (const [name, end, text] of [["is left right after it", typeAndLeave, "So 2AM"], ["is frozen in the same event and killed", typeAndKill, "Mo, ok"]]) {
  test(`every key is safe in the app when the page ${name}`, {skip}, async () => {
    const desk = new ScriptedApp(bench);
    await desk.open();
    for (let at = 0; at < text.length; at += 1) {
      await bench.press(server);
      await ready(tab);
      await tab.run(key => { const area = document.querySelector(`[data-key='${key}']`); area.focus(); area.setSelectionRange(area.value.length, area.value.length); }, backup);
      assert.equal(await tab.run(() => document.activeElement.value), text.slice(0, at), "the next page shows what the app holds");
      await end(text[at], text.slice(0, at + 1), desk);
      await tab.send("Page.navigate", {url: "about:blank"});
      assert.equal(desk.fields.window?.value, text.slice(0, at + 1), `after ${at + 1} keys`);
      await desk.open();
    }
    assert.equal(desk.kinds("draft_edit").length, text.length, "one request for each key, and none later");
  });
}

/* CL-1023 (W2): when the app moves the page on (`move(step)`), a field in use beside the request keeps focus.
 * Must be tested in WebKit as well as Chromium, because Chromium can bounce focus back after `focusout`. */
for (const width of [1280, 1000]) {
  test(`when the app moves Needs You on (${width} px), the search field in use keeps focus and every typed letter`, {skip}, async () => {
    const desk = new ScriptedApp(bench);
    await desk.open();
    await bench.press(server);
    await ready(tab);
    await tab.send("Emulation.setDeviceMetricsOverride", {width, height: 800, deviceScaleFactor: 1, mobile: false});
    await wait(150);
    await tab.run(() => {
      document.querySelector("[data-key='search']").focus();
      window.focusTrace = [];
      const name = node => node?.dataset?.key ?? node?.id ?? node?.tagName;
      for (const type of ["focusout", "focusin"]) {
        document.addEventListener(type, event => window.focusTrace.push(`${type}:${name(event.target)}`), true);
      }
    });
    await tab.send("Input.insertText", {text: "p"});
    await wait(500);
    await tab.run(() => { window.focusTrace = []; void window.__checklistPage.move(1); });
    await tab.send("Input.insertText", {text: "x"});
    await wait(30);
    await tab.send("Input.insertText", {text: "y"});
    await wait(500);
    const after = await tab.run(() => ({
      focus: document.activeElement?.dataset?.key ?? document.activeElement?.id,
      search: document.querySelector("[data-key='search']")?.value,
      open: document.getElementById("detail").checkVisibility() ? document.getElementById("detail-heading").textContent.trim() : null,
      trace: window.focusTrace,
    }));
    assert.equal(after.open, "Approve the new start page", `next request must open (${JSON.stringify(after)})`);
    assert.equal(after.focus, "search", `search field must keep focus (${JSON.stringify(after)})`);
    assert.equal(after.search, "pxy", `letters typed during move must not be lost (${JSON.stringify(after)})`);
    assert.deepEqual(after.trace, [], `focus must never leave search (${JSON.stringify(after)})`);
  });
}
