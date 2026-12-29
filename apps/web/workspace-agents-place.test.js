/* Regression checks for settle() and patch() in workspace-agents-place.js in a real browser: dynamic form fields never take a neighbor's text. */
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import http from "node:http";
import {after, before, test} from "node:test";
import {fileURLToPath} from "node:url";
import {Tab, findBrowser} from "./testing/browser.js";

const app = fileURLToPath(new URL(".", import.meta.url));
const browser = findBrowser();
const skip = browser ? false : "no Chromium: set CHECKLIST_BROWSER";
const files = new Set(["/dom.js", "/workspace-agents-place.js"]);
const page = '<!doctype html><meta charset="utf-8"><main class="pane"><div id="root"></div></main>';
const csp = "default-src 'self'; script-src 'self'; object-src 'none'; base-uri 'none'";

let server, tab, origin;

function startServer() {
  const srv = http.createServer((request, response) => {
    const send = (type, body) => response.writeHead(200, {"content-type": type, "content-security-policy": csp, "cache-control": "no-store"}).end(body);
    if (request.url === "/") return send("text/html; charset=utf-8", page);
    if (files.has(request.url)) return send("text/javascript; charset=utf-8", readFileSync(app + request.url.slice(1)));
    return response.writeHead(404).end();
  });
  return new Promise(done => { srv.listen(0, "127.0.0.1", () => done(srv)); });
}

/** Runs inside Chromium: installs helper builders using the real dom.js and workspace-agents-place.js. */
async function installHarness() {
  const [{el}, {redraw}] = await Promise.all([import("/dom.js"), import("/workspace-agents-place.js")]);
  const root = document.getElementById("root"), announced = [];
  const how = {isPassive: true, announce: text => announced.push(text)};
  const makeField = ({tag = "input", type, key, value, attrs = {}}) => {
    const node = el(tag, {attrs: {...(tag === "input" ? {type: type ?? "text"} : {}), ...attrs}, data: key ? {key} : {}});
    if (value !== undefined) node.value = value;
    return node;
  };
  const choice = (type, key, name) => el("label", {}, el("input", {attrs: {type, name}, data: {key}}), el("span", {text: key}));
  const section = item => {
    if (item.kind === "choices") {
      const extra = item.showOther ? makeField({tag: "textarea", key: item.otherKey, value: item.otherValue ?? ""}) : el("button", {text: "Other", data: {key: `${item.key}:other`}});
      return el("fieldset", {data: {item: item.key}}, ...item.options.map(opt => choice(item.inputType, opt, item.key)), extra);
    }
    if (item.kind === "text") {
      return el("fieldset", {data: {item: item.key}}, makeField({tag: item.tag, key: item.fieldKey, value: item.value, attrs: item.attrs}));
    }
    return el("div", {className: item.className}, makeField({value: item.value}));
  };
  const formItems = ({showTop = false, showOther = false, otherValue = "", bValue = "Sunday night", bReadOnly = false, dValue = "Two disks", dropA = false} = {}) => [
    ...(showTop ? [{kind: "text", key: "q:top", tag: "input", fieldKey: "field:top", value: "Top note"}] : []),
    ...(dropA ? [] : [{kind: "choices", key: "q:a", inputType: "radio", options: ["a:0", "a:1"], showOther, otherKey: "field:a", otherValue}]),
    {kind: "text", key: "q:b", tag: "textarea", fieldKey: "field:b", value: bValue, attrs: {readonly: bReadOnly}},
    {kind: "choices", key: "q:c", inputType: "checkbox", options: ["c:0", "c:1"], showOther: false},
    {kind: "text", key: "q:d", tag: "input", fieldKey: "field:d", value: dValue},
  ];
  window.harness = {
    announced,
    reset() { root.replaceChildren(); announced.length = 0; },
    drawForm(items) { redraw(root, [el("div", {data: {item: "form"}}, ...items.map(section))], how); },
    drawPreset(options) { this.drawForm(formItems(options)); },
    values() { return [...root.querySelectorAll("input, textarea")].map(node => [node.dataset.key ?? node.parentElement.className, node.type, node.value, node.getAttribute("value")]); },
    focus(key, caret) {
      const node = root.querySelector(`[data-key="${key}"]`);
      node.focus();
      if (caret !== undefined) node.setSelectionRange(caret, caret);
      return node;
    },
    nodeOf(key) { return root.querySelector(`[data-key="${key}"]`); },
  };
}

const textRows = rows => rows.filter(([, type]) => type === "textarea" || type === "text").map(([key, , value]) => [key, value]);
const badChoices = rows => rows.filter(([, type, value, attr]) => (type === "radio" || type === "checkbox") && (value !== "on" || attr !== null));

before(async () => {
  if (skip) return;
  server = await startServer();
  origin = `http://127.0.0.1:${server.address().port}`;
  tab = await Tab.open(browser);
  await tab.send("Page.navigate", {url: `${origin}/`});
  await tab.until("harness page", () => document.getElementById("root") !== null);
  await tab.run(installHarness);
});

after(async () => {
  if (tab) await tab.close();
  if (server) {
    server.closeAllConnections();
    server.close();
  }
});

test("dynamically appearing fields never shift text to neighboring fields or choices", {skip}, async () => {
  const result = await tab.run(() => {
    const h = window.harness;
    h.reset();
    h.drawPreset();
    const bNode = h.focus("field:b", 6), dNode = h.nodeOf("field:d");
    // Field appears inside q:a before focused/filled field:b and field:d.
    h.drawPreset({showOther: true, otherValue: ""});
    const afterInsert = h.values();
    const keptIdentity = h.nodeOf("field:b") === bNode && h.nodeOf("field:d") === dNode;
    const keptFocus = document.activeElement === bNode && bNode.selectionStart === 6;
    // Another field appears at the very top while field:a already holds text.
    h.drawPreset({showTop: true, showOther: true, otherValue: "On the moon"});
    return {afterInsert, keptIdentity, keptFocus, afterTop: h.values()};
  });
  assert.deepEqual(textRows(result.afterInsert), [["field:a", ""], ["field:b", "Sunday night"], ["field:d", "Two disks"]]);
  assert.deepEqual(badChoices(result.afterInsert), [], "no radio or checkbox receives a neighbor's text");
  assert.equal(result.keptIdentity, true, "surviving field DOM nodes are reused");
  assert.equal(result.keptFocus, true, "focused field keeps focus and caret position");
  assert.deepEqual(textRows(result.afterTop), [["field:top", "Top note"], ["field:a", "On the moon"], ["field:b", "Sunday night"], ["field:d", "Two disks"]]);
  assert.deepEqual(badChoices(result.afterTop), []);
  assert.deepEqual(tab.problems, []);
});

test("dynamically disappearing fields never shift text to surviving fields", {skip}, async () => {
  const result = await tab.run(() => {
    const h = window.harness;
    h.reset();
    h.drawPreset({showTop: true, showOther: true, otherValue: "On the moon"});
    const bNode = h.focus("field:b", 6), dNode = h.nodeOf("field:d");
    // Both leading dynamic fields disappear before focused/filled field:b and field:d.
    h.drawPreset({showTop: false, showOther: false});
    const afterRemove = h.values();
    const keptIdentity = h.nodeOf("field:b") === bNode && h.nodeOf("field:d") === dNode;
    const keptFocus = document.activeElement === bNode && bNode.selectionStart === 6;
    // Leading section disappears while field:b is replaced due to an attribute change.
    h.drawPreset({dropA: true, bReadOnly: true});
    return {afterRemove, keptIdentity, keptFocus, afterDropAndReplace: h.values()};
  });
  assert.deepEqual(textRows(result.afterRemove), [["field:b", "Sunday night"], ["field:d", "Two disks"]]);
  assert.equal(result.keptIdentity, true);
  assert.equal(result.keptFocus, true);
  assert.deepEqual(textRows(result.afterDropAndReplace), [["field:b", "Sunday night"], ["field:d", "Two disks"]]);
  assert.deepEqual(badChoices(result.afterDropAndReplace), []);
  assert.deepEqual(tab.problems, []);
});

test("reordering fields, updating values in place, and unkeyed wrapper insertions keep each field's own value", {skip}, async () => {
  const result = await tab.run(() => {
    const h = window.harness;
    h.reset();
    const b = value => ({kind: "text", key: "q:b", tag: "textarea", fieldKey: "field:b", value});
    const d = value => ({kind: "text", key: "q:d", tag: "input", fieldKey: "field:d", value});
    h.drawForm([b("Sunday night"), d("Two disks")]);
    const bNode = h.nodeOf("field:b"), dNode = h.nodeOf("field:d");
    // Equal DOM structure: value updates still sync in place without replacing nodes.
    h.drawForm([b(""), d("Two disks")]);
    const afterClear = {values: h.values(), sameNodes: h.nodeOf("field:b") === bNode && h.nodeOf("field:d") === dNode};
    // Simultaneous structure change and value update.
    h.drawForm([{kind: "text", key: "q:a", tag: "input", fieldKey: "field:a", value: "Fresh"}, b("Restored"), d("Three disks")]);
    const afterMixed = h.values();
    // Reordering keyed fields preserves both nodes and values.
    h.drawForm([d("Three disks"), b("Restored")]);
    const afterReorder = {values: h.values(), sameNodes: h.nodeOf("field:b") === bNode && h.nodeOf("field:d") === dNode};
    // Unkeyed fields when a wrapper with a different class is inserted first.
    h.reset();
    h.drawForm([{kind: "raw", className: "row", value: "alpha"}, {kind: "raw", className: "row", value: "beta"}]);
    h.drawForm([{kind: "raw", className: "lead", value: "intro"}, {kind: "raw", className: "row", value: "alpha"}, {kind: "raw", className: "row", value: "beta"}]);
    return {afterClear, afterMixed, afterReorder, afterUnkeyed: h.values()};
  });
  const pairs = rows => rows.map(([key, , value]) => [key, value]);
  assert.deepEqual(pairs(result.afterClear.values), [["field:b", ""], ["field:d", "Two disks"]]);
  assert.equal(result.afterClear.sameNodes, true);
  assert.deepEqual(pairs(result.afterMixed), [["field:a", "Fresh"], ["field:b", "Restored"], ["field:d", "Three disks"]]);
  assert.deepEqual(pairs(result.afterReorder.values), [["field:d", "Three disks"], ["field:b", "Restored"]]);
  assert.equal(result.afterReorder.sameNodes, true);
  assert.deepEqual(pairs(result.afterUnkeyed), [["lead", "intro"], ["row", "alpha"], ["row", "beta"]]);
  assert.deepEqual(tab.problems, []);
});

test("reused interactive controls sync listeners in place without losing focus or invoking stale closures", {skip}, async () => {
  const result = await tab.run(async () => {
    const [{el}, {redraw}] = await Promise.all([import("/dom.js"), import("/workspace-agents-place.js")]);
    const root = document.getElementById("root"), log = [];
    const how = {isPassive: true, announce: () => {}};
    root.replaceChildren();
    const draw = (ver, attach = true) => redraw(root, [el("div", {data: {item: "ctl"}},
      el("button", {text: "Act", data: {key: "btn:act"}, on: attach ? {click: () => log.push(`click:${ver}`)} : {}}),
      el("input", {attrs: {type: "checkbox"}, data: {key: "opt:1"}, on: attach ? {change: () => log.push(`change:${ver}`)} : {}}),
    )], how);
    draw("v1");
    const btn = root.querySelector('[data-key="btn:act"]'), chk = root.querySelector('[data-key="opt:1"]');
    btn.focus();
    btn.click();
    draw("v2");
    const sameBtn = root.querySelector('[data-key="btn:act"]') === btn;
    const sameChk = root.querySelector('[data-key="opt:1"]') === chk;
    const keptFocus = document.activeElement === btn;
    btn.click();
    chk.click();
    draw("v3", false);
    btn.click();
    return {log, sameBtn, sameChk, keptFocus};
  });
  assert.deepEqual(result.log, ["click:v1", "click:v2", "change:v2"]);
  assert.equal(result.sameBtn, true);
  assert.equal(result.sameChk, true);
  assert.equal(result.keptFocus, true);
  assert.deepEqual(tab.problems, []);
});
