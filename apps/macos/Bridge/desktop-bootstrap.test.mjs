import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {Script} from "node:vm";

const read = name => readFileSync(new URL("../../desktop/src/" + name, import.meta.url), "utf8");
const bootstrap = read("bootstrap.js").replace("__DRAFTS__", read("drafts.js"));
const compete = read("window/registry/compete.js");

test("desktop drafts compose with loopback, signed service and secondary view probes", () => {
  const mac = readFileSync(new URL("./workspace-probe.js", import.meta.url), "utf8");
  for (const script of ["", read("probe.js"), read("service-probe.js") + mac,
    compete + read("window/registry/checks.js")]) {
    new Script(bootstrap.replace("__PROBE__", script));
  }
  new Script(bootstrap.replace("__PROBE__", read("service-probe.js") + mac + compete));
});

test("only smoke views send sanitized failure details", async () => {
  for (const smoke of [false, true]) {
    const calls = [];
    const host = Object.freeze({});
    const desktop = {async request(operation) { calls.push(operation); }};
    const window = {checklistDesktop: desktop, ipc: {postMessage: message => calls.push(message)}};
    const code = bootstrap.replaceAll("__SMOKE__", String(smoke))
      .replace(/const module = await import.*;/, "const module = adapter;")
      .replace("__PROBE__", 'smokeStage = "answer event"; throw new DOMException("private", "TimeoutError");');
    new Script(code).runInNewContext({
      window, top: window, location: {href: "__DOCUMENT__"}, DOMException,
      adapter: {installDesktopAdapter: () => ({desktop, host})},
    });
    await new Promise(resolve => setImmediate(resolve));
    assert.deepEqual(calls, ["place", smoke ? "smoke-timeout:answer event" : "failed"]);
  }
});

test("standalone drafts do not require a desktop adapter", () => {
  const window = {};
  new Script(read("drafts.js")).runInNewContext({window});
  assert.equal(typeof window.checklistDrafts.read, "function");
  assert.equal(window.checklistImportClipboard, undefined);
});

test("a second native clipboard action appends to the existing floating draft", async () => {
  const window = {}, calls = [], title = {value: "Existing"};
  const brief = {value: "Body", dispatchEvent: event => calls.push(event.type)};
  const form = {elements: {title, brief}, isConnected: true, querySelector: () => ({disabled: false})};
  const desktop = {capabilities: {place: "capture"}};
  const place = async value => {
    calls.push(value);
    return {id: "import", text: "Clipboard"};
  };
  new Script(read("drafts.js")).runInNewContext({window, document: {querySelector: () => form}, Event, desktop, place});
  await window.checklistImportClipboard("import");
  assert.equal(title.value, "Existing");
  assert.equal(brief.value, "Body\nClipboard");
  assert.deepEqual(calls, ['capture_clipboard:{"id":"import"}', "input"]);
  await window.checklistImportClipboard("other");
  assert.equal(brief.value, "Body\nClipboard");
});
