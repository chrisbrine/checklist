import assert from "node:assert/strict";
import {test} from "node:test";
import {fill, openPage, press, skip} from "./testing/owner-browser.js";

// Install the floating host before the first rail paint. Later icon loads also repaint the rail.
function floatingHost() {
  window.actions = [];
  window.checklistDesktop = {capabilities: {capabilities: ["workspaces"], place: "capture"},
    request: async (_, {place}) => place === "settings:get" ? {settings: {zoom: 100}} : actions.push(place)};
  window.saved = new Map();
  window.checklistDrafts = {
    get: async key => saved.get(String(key)) ?? "",
    set: async (key, text) => saved.set(String(key), text),
    clear: async (key, text) => { if (saved.get(String(key)) === text) saved.delete(String(key)); },
  };
  window.confirm = () => false;
  const fetch = window.fetch.bind(window);
  window.fetch = (input, init) => init?.method === "PUT"
    ? new Promise(resolve => { window.rejectUpload = () => resolve(new Response("offline", {status: 503})); })
    : fetch(input, init);
}

async function failedUpload(t) {
  const {tab, sent} = await openPage(t, "tickets", null, {beforeBoot: floatingHost});
  await tab.until("focused floating capture", () => document.activeElement?.matches('dialog[open] input[name="title"]'));
  assert.equal(await tab.run(() => document.querySelectorAll("dialog[open]").length), 1);
  await tab.run(() => {
    const form = document.querySelector("dialog form");
    const data = new DataTransfer();
    data.items.add(new File(["one"], "one.txt"));
    form.dispatchEvent(new DragEvent("drop", {dataTransfer: data}));
  });
  await fill(tab, {title: "Do not duplicate", epic_id: "e"});
  await tab.until("upload in flight", () => Boolean(window.rejectUpload));
  await tab.run(async () => {
    window.confirm = () => true;
    await window.checklistCloseCapture(true);
    window.confirm = () => false;
    window.rejectUpload();
  });
  await tab.until("completed upload failure", () => document.querySelector("dialog[open]")?.innerText.includes("Discard and close"));
  await tab.run(() => window.checklistCloseCapture());
  assert.deepEqual(await tab.run(() => actions), []);
  return {tab, sent};
}

for (const path of ["button", "Escape", "native close", "Quit"]) {
  test("Quick Capture preserves the created ticket after a failed upload and " + path, {skip}, async t => {
    const {tab, sent} = await failedUpload(t);
    await tab.run(() => { window.confirm = () => true; });
    if (path === "button") await press(tab, "Discard and close");
    else if (path === "Escape") await tab.send("Input.dispatchKeyEvent", {type: "keyDown", key: "Escape", windowsVirtualKeyCode: 27});
    else await tab.run(quit => window.checklistCloseCapture(quit), path === "Quit");
    await tab.until("host close", () => actions.length === 1);
    assert.deepEqual(await tab.run(() => actions), ["window:" + (path === "Quit" ? "finish-quit" : "close")]);
    const receipt = await tab.run(() => JSON.parse(saved.get("capture,floating,1,form")).captureRecovery);
    assert.equal(receipt.command, sent[0].command_id);
    assert.equal(receipt.files[0].name, "one.txt");
    assert.ok(receipt.files[0].upload);
    assert.doesNotMatch(JSON.stringify(receipt), /upload_token|single-use/);
    assert.equal(await tab.run(() => document.querySelectorAll("dialog[open]").length), 0);
    await press(tab, "Settings");
    await press(tab, "New ticket");
    await tab.until("receipt shown", () => document.querySelector("dialog")?.innerText.includes("Start a different ticket"));
    assert.equal(await tab.run(() => {
      const form = document.querySelector("dialog form");
      form.requestSubmit();
      return form.querySelector('[type="submit"]').disabled && form.innerText.includes("one.txt");
    }), true);
    await press(tab, "Start a different ticket");
    await tab.until("fresh blank form", () => !document.querySelector("dialog fieldset").disabled);
    assert.equal(await tab.run(() => document.querySelector("dialog input[name=title]").value), "");
    assert.equal(sent.filter(event => event.url.endsWith("/task_create")).length, 1);
    assert.deepEqual(tab.problems, []);
  });
}
