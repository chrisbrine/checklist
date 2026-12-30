import test from "node:test";
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {runInNewContext} from "node:vm";
import {ownTickets} from "../../web/needs-you-reads.js";

const source = readFileSync(new URL("./window.js", import.meta.url), "utf8");
const documentURL = "checklist-app://localhost/index.html";
function host({href = documentURL + "#settings", child = false} = {}) {
  const sent = [], listeners = {};
  const addEventListener = (name, listener) => { listeners[name] = listener; };
  const window = {webkit: {messageHandlers: {checklistMac: {postMessage: value => sent.push(value)}}}};
  const document = {addEventListener, querySelector: () => ({querySelector: () => ({textContent: "3"})})};
  const setTimeout = callback => { listeners.timer = callback; };
  runInNewContext(source, {window, top: child ? {} : window, document, addEventListener, location: {href},
    Blob, File, Event, btoa, atob, setTimeout, clearTimeout() {}, MutationObserver: class { observe() {} },
    DataTransfer: class {
      files = [];
      items = {add: file => this.files.push(file)};
    }});
  return {sent, window, document, listeners};
}

test("the native bridge ignores foreign documents, subframes and unexpected queries", () => {
  for (const options of [{child: true}, {href: documentURL + "?x"}, {href: "https://localhost/index.html"}]) {
    const {listeners, window} = host(options);
    assert.deepEqual(listeners, {});
    assert.equal(window.checklistDesktopExport, undefined);
    assert.equal(window.checklistMacAction, undefined);
  }
});

test("Mac menu actions use enabled shared controls and respect active dialogs", () => {
  const {document, window} = host();
  const clicks = [];
  const settings = {textContent: "Settings", click: () => clicks.push("settings")};
  const inbox = {click: () => clicks.push("inbox")};
  const controls = {querySelectorAll: () => [settings]};
  let modal = false;
  document.querySelector = selector => {
    if (selector === "dialog[open]") return modal;
    if (selector === ".owner-controls:not([hidden])") return controls;
    if (selector === '[data-key="nav:inbox"]') return inbox;
    throw new Error("Unrecognized selector");
  };
  assert.equal(window.checklistMacAction("settings"), true);
  assert.equal(window.checklistMacAction("inbox"), true);
  assert.equal(window.checklistMacAction("unknown"), false);
  settings.disabled = true;
  assert.equal(window.checklistMacAction("settings"), false);
  modal = true;
  assert.equal(window.checklistMacAction("inbox"), false);
  assert.deepEqual(clicks, ["settings", "inbox"]);
});

test("Finder delivery stages the chosen bytes only on the active ticket form", async () => {
  const {window, document} = host();
  const incoming = [{name: "example.bin", bytes: "AAH/"}];
  const input = {dispatchEvent(event) { assert.equal(event.type, "change"); }};
  const form = {querySelector: selector => selector === 'input[type="file"]' ? input : null};
  document.querySelector = selector => selector === "dialog[open]" ? {} : null;
  assert.equal(window.checklistMacCapture(incoming), false);
  assert.equal(input.files, undefined);
  document.querySelector = () => form;
  assert.equal(window.checklistMacCapture(incoming), true);
  assert.equal(input.files[0].name, "example.bin");
  assert.equal(Buffer.from(await input.files[0].arrayBuffer()).toString("base64"), "AAH/");
});

test("only trusted project download clicks reach Quick Look", () => {
  const {listeners, sent} = host();
  let stops = 0;
  const click = (path, isTrusted) => listeners.click({target: {closest: () => ({getAttribute: () => path})},
    isTrusted, preventDefault() { stops += 1; }});
  const path = "/v1/web/projects/p1_78/files/abc?sha256=digest&download=1";
  click(path, false);
  click("/v1/other?sha256=digest&download=1", true);
  click(path + "0", true);
  click(path, true);
  assert.equal(stops, 1);
  assert.deepEqual(sent, [path]);
});

test("native whole downloads keep the exact selector and use only the binary operation", async () => {
  const {window} = host();
  const project = "/v1/web/projects/p1_78/";
  const exact = "?object_version=7&sha256=" + "a".repeat(64) + "&download=1";
  for (const suffix of ["tickets/t/attachments/a/original", "tickets/t/attachments/a/preview",
    "media/r/i/t/daa42e52-8ef2-4429-8399-6524629532bb"]) {
    const path = project + suffix + exact;
    const reply = {status: 200, bytes_base64: "AP+A", type: "application/octet-stream"};
    window.checklistDesktop = {request(operation, fields) {
      assert.equal(operation, "downloadBytes");
      assert.deepEqual({...fields}, {path, range: ""});
      return Promise.resolve(reply);
    }};
    assert.equal(await window.checklistMacDownload(path), reply);
    window.checklistDesktop.request = () => Promise.reject(new Error("refused"));
    await assert.rejects(window.checklistMacDownload(path), /refused/);
  }
});

test("badge adds owner tasks to open requests using the shared owner filter and ignores stale results", async () => {
  const {listeners, window, sent, document} = host();
  const pending = [];
  window.checklistDesktop = {request(operation, {path}) {
    assert.equal(operation, "read");
    assert.equal(path, "/v1/tickets?limit=1&filter=" + ownTickets + "&facets=none");
    return new Promise(resolve => pending.push(count => resolve({
      body: JSON.stringify({data: {tickets_page: {human_task_count: count}}}),
    })));
  }};
  listeners.DOMContentLoaded();
  const stale = listeners.timer();
  listeners.checklistChange();
  const fresh = listeners.timer();
  pending[1](6);
  await fresh;
  pending[0](1);
  await stale;
  const cap = listeners.timer();
  pending[2](98);
  await cap;
  window.checklistDesktop.request = async () => { throw new Error("offline"); };
  await listeners.timer();
  document.querySelector = () => null;
  await listeners.timer();
  assert.deepEqual(sent, ["ready", 9, 100, 3, 0]);
});

test("native export requires a real click, bounds every chunk and forgets bytes on finish", async () => {
  const {window, sent} = host();
  let click;
  const link = {download: "Checklist-project.json", addEventListener: (_, handler) => { click = handler; }};
  const data = new Uint8Array(262145).fill(255);
  window.checklistDesktopExport(link, new Blob([data]));
  click({isTrusted: false});
  assert.equal(sent.length, 0);
  click({isTrusted: true, preventDefault() {}});
  click({isTrusted: true, preventDefault() {}});
  assert.equal(sent.length, 1);
  assert.equal(sent[0].name, link.download);
  assert.equal(sent[0].size, data.length);
  assert.equal(await window.checklistMacChunk(-1, 5), null);
  assert.equal(await window.checklistMacChunk(0, data.length), null);
  assert.equal(await window.checklistMacChunk(0, 262144), Buffer.from(data.slice(0, -1)).toString("base64"));
  assert.equal(await window.checklistMacChunk(262144, 1), "/w==");
  window.checklistMacFinish();
  assert.equal(await window.checklistMacChunk(0, 1), null);
});

test("cross-window checklistChange event with detail.project schedules bridge refresh cleanly", async () => {
  const {listeners, window, sent} = host();
  const requests = [];
  window.checklistDesktop = {request(operation, fields) {
    requests.push({operation, fields});
    return Promise.resolve({body: JSON.stringify({data: {tickets_page: {human_task_count: 2}}})});
  }};
  listeners.checklistChange({detail: {project: "project-one"}});
  await listeners.timer();
  assert.equal(requests.length, 1);
  assert.equal(requests[0].operation, "read");
  assert.deepEqual(sent, [5]);
});
