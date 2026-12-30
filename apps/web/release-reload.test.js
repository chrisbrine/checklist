import assert from "node:assert/strict";
import {test} from "node:test";
import {hasUnsent, releaseProbe, ReleaseNotice, watchRelease} from "./release-reload.js";

const manifest = JSON.stringify({schema_version: 1, files: [{path: "main.js", sha256: "a".repeat(64)}]});
const response = (tag = null) => new Response(manifest, {headers: {"Content-Type": "application/json", ...(tag ? {ETag: tag} : {})}});

class Element extends EventTarget {
  dataset = {};
  children = [];
  append(...items) { this.children.push(...items); }
  remove() { this.removed = true; }
  setAttribute(key, value) { this[key] = value; }
  click() { this.dispatchEvent(new Event("click")); }
}

function page() {
  const document = Object.assign(new EventTarget(), {
    fields: [], createElement: () => new Element(), querySelector: () => null,
    querySelectorAll() { return this.fields; },
  });
  const win = Object.assign(new EventTarget(), {
    document, location: {origin: "https://checklist.invalid", protocol: "https:"},
    setInterval(callback, delay) { this.delay = delay; this.tick = callback; return 33; },
    clearInterval(timer) { this.cleared = timer; },
    PerformanceObserver: class {
      static supportedEntryTypes = ["resource"];
      constructor(callback) { win.resource = name => callback({getEntries: () => [{name}]}); }
      observe() {}
      disconnect() { win.disconnected = true; }
    },
  });
  return win;
}

function fixture(extra = {}) {
  const state = {calls: 0, version: "build:first", reloads: 0};
  const win = page(), forms = new Map(), bar = new Element();
  const probe = async () => { state.calls++; return state.version; };
  const notice = new ReleaseNotice(forms, bar, () => state.reloads++, {window: win, probe, ...extra});
  return {state, win, doc: win.document, forms, bar, notice};
}

async function changed() {
  const result = fixture();
  assert.equal(await result.notice.look(), false);
  result.state.version = "build:next";
  assert.equal(await result.notice.look(true), true);
  const [text, button] = result.bar.children[0].children;
  return {...result, text, button};
}

test("same-origin manifest uses a fresh request and strong digest when ETag is absent", async () => {
  const probe = releaseProbe(async (url, opts) => {
    assert.equal(url, "/asset-manifest.json");
    assert.equal(opts.redirect, "error");
    assert.equal(opts.cache, "no-store");
    assert.equal(opts.mode, "same-origin");
    return response();
  });
  const baseline = await probe();
  assert.match(baseline, /^build:[a-f0-9]{64}$/);
  assert.equal(await probe(), baseline);
  assert.equal(await releaseProbe(async () => response('"123"'))(), 'manifest:"123"');
  assert.equal(await releaseProbe(async () => response('"123"'), baseline)(), baseline);
});

test("edge without an exposed manifest compares the deployed assets together", async () => {
  let tag = "first", misses = 0;
  const probe = releaseProbe(async (path, opts) => {
    if (path === "/asset-manifest.json") { misses++; return new Response(null, {status: 404}); }
    assert.equal(opts.method, "HEAD");
    return response(path === "/workspace-boot.js" ? tag : "unchanged");
  });
  const first = await probe();
  tag = "second";
  assert.notEqual(first, await probe());
  assert.equal(misses, 1);
});

test("login, error and invalid inventory responses cannot announce a release", async () => {
  for (const value of [new Response("sign in"), new Response(null, {status: 401}), Response.json({files: []})]) {
    assert.equal(await releaseProbe(async () => value)(), null);
  }
  const sha = "b".repeat(64);
  const probe = releaseProbe(async () => new Response(null, {headers: {"X-Checklist-Web-SHA256": sha}}));
  assert.equal(await probe(), "build:" + sha);
});

test("never auto-reload, never override a dirty composer, check on each click", async () => {
  const {button, text, doc, state, notice, bar} = await changed();
  assert.equal(state.reloads, 0);
  const field = {value: "keep this", defaultValue: ""};
  doc.fields.push(field);
  button.click();
  button.click();
  assert.match(text.textContent, /draft/);
  assert.equal(field.value, "keep this");
  assert.equal(state.reloads, 0);
  field.value = "";
  doc.dispatchEvent(new Event("compositionstart"));
  button.click();
  assert.equal(state.reloads, 0);
  doc.dispatchEvent(new Event("compositionend"));
  await notice.look(true);
  assert.equal(bar.children.length, 1);
  button.click();
  assert.equal(state.reloads, 1);
});

test("hidden drafts, pending commands and failed submissions survive reload requests", async () => {
  const {forms, state, button} = await changed();
  for (const form of [{draft: {nested: ["unsent"]}}, {busy: true}, {retry: true}, {draft: {file: new Blob()}}]) {
    forms.set("closed", form);
    button.click();
    assert.equal(state.reloads, 0);
  }
  forms.clear();
  button.click();
  assert.equal(state.reloads, 1);
});

test("changed selections, file attachments, toggles, deleted defaults and rich text are dirty", () => {
  const doc = page().document;
  for (const field of [{type: "checkbox", checked: true, defaultChecked: false}, {type: "file", files: [{}]},
    {value: "", defaultValue: "old"}, {options: [{selected: true, defaultSelected: false}]},
    {isContentEditable: true, textContent: "draft"}]) {
    doc.fields = [field];
    assert.ok(hasUnsent(new Map(), doc, new WeakSet([field])));
  }
});

test("visibility, online, reconnect and timer coalesce requests and stop cleanly", async () => {
  const {win, state, notice, doc} = fixture();
  await notice.look();
  doc.hidden = true;
  win.tick();
  assert.equal(state.calls, 1);
  doc.hidden = false;
  for (const trigger of [() => win.tick(), () => win.dispatchEvent(new Event("online")),
    () => doc.dispatchEvent(new Event("visibilitychange")), () => win.resource(win.location.origin + "/v1/events")]) {
    const before = state.calls;
    trigger();
    await notice.look(true);
    assert.equal(state.calls, before + 1);
  }
  notice.stop();
  assert.equal(win.cleared, 33);
  assert.equal(win.disconnected, true);
  assert.equal(await notice.look(true), false);
});

test("outage retains the notice and rollback removes it, including a stale reload button", async () => {
  const {notice, state, button} = await changed();
  const probe = notice.probe;
  notice.probe = async () => { throw new Error("offline"); };
  assert.equal(await notice.look(true), true);
  notice.probe = probe;
  state.version = "build:first";
  assert.equal(await notice.look(true), false);
  button.click();
  assert.equal(state.reloads, 0);
});

test("desktop and stopped tabs never publish a late notice", async () => {
  const win = page();
  win.__checklistHost = {};
  const desktop = fixture({window: win});
  assert.equal(await desktop.notice.look(true), false);
  assert.equal(desktop.state.calls, 0);
  const {notice, state} = fixture();
  await notice.look();
  state.version = "build:new";
  const pending = notice.look(true);
  notice.stop();
  assert.equal(await pending, false);
});

test("the wired notice checks an idle visible tab without replacing the CL-1026 actions", () => {
  const win = page(), calls = [];
  const reload = () => assert.fail("the watcher must never reload a tab");
  const notice = {look: async force => { calls.push(force); }, reload, forms: new Map([["note", {draft: {text: "keep"}}]])};
  const watched = watchRelease(notice, {window: win});
  assert.equal(watched, notice);
  assert.equal(watched.reload, reload);
  assert.equal(win.delay, 60000);
  assert.deepEqual(calls, []);
  win.tick();
  win.document.hidden = true;
  win.tick();
  win.dispatchEvent(new Event("online"));
  assert.deepEqual(calls, [false]);
  win.document.hidden = false;
  win.document.dispatchEvent(new Event("visibilitychange"));
  for (const event of ["pageshow", "online", "checklist:sse-reconnect"]) win.dispatchEvent(new Event(event));
  assert.deepEqual(calls, Array(5).fill(false));
  assert.equal(watched.forms.get("note").draft.text, "keep");
  win.dispatchEvent(Object.assign(new Event("pagehide"), {persisted: true}));
  win.dispatchEvent(new Event("pageshow"));
  assert.equal(calls.length, 6);
  win.dispatchEvent(new Event("pagehide"));
  assert.equal(win.cleared, 33);
  win.dispatchEvent(new Event("online"));
  win.dispatchEvent(new Event("checklist:sse-reconnect"));
  win.document.dispatchEvent(new Event("visibilitychange"));
  assert.equal(calls.length, 6);
});

test("watchRelease never schedules browser probes for desktop shells", () => {
  const win = page();
  win.__checklistHost = {};
  const notice = {look: () => assert.fail("desktop should use its host")};
  assert.equal(watchRelease(notice, {window: win}), notice);
  assert.equal(win.tick, undefined);
});
