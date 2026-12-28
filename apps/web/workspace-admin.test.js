import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {useHost} from "./host.js";
import {installDom} from "./testing/fake-dom.js";
import {adminBridge} from "./workspace-admin-bridge.js";
import {startAdmin} from "./workspace-admin.js";

const cases = JSON.parse(readFileSync(new URL("../macos/Tests/Shared/workspace-admin-cases.json", import.meta.url)));
const operations = ["admin_read", "admin_draft", "admin_propose"];
const version = "A251FFDE-35BE-4F0C-A922-DAA70AA11288";
const fixture = cases[0];

function receipt({area, draft, field, proposal}, snapshot = version, status = "ready") {
  const payload = JSON.stringify({
    display: {name: "Games"}, drafts: {[draft]: {[field]: 12}}, proposals: [proposal], status, message: "",
  });
  return {area, schema: "1", payload, snapshot};
}

for (const item of cases) {
  test(`${item.area} passes only the offered draft then a proposal without arguments`, async () => {
    const calls = [];
    const {area, draft, field, proposal} = item;
    const bridge = adminBridge(area, {async request(kind, fields) {
      calls.push([kind, fields]);
      return receipt(item, crypto.randomUUID(), ["ready", "saved", "recorded"][calls.length - 1]);
    }}, assert.fail);
    const {port} = bridge;
    assert.equal(port.area, area);
    const shown = await port.read();
    assert.equal(shown.status, "ready");
    const saved = await port.draft(shown.version, draft, {[field]: "example"});
    assert.equal(saved.status, "saved");
    await assert.rejects(port.propose(shown.version, proposal));
    const result = port.propose(saved.version, proposal);
    await assert.rejects(port.propose(saved.version, proposal));
    assert.equal((await result).status, "recorded");
    assert.deepEqual(calls, [
      ["admin_read", {area, schema: "1"}],
      ["admin_draft", {area, schema: "1", snapshot: shown.version, control: draft, values: JSON.stringify({[field]: "example"})}],
      ["admin_propose", {area, schema: "1", snapshot: saved.version, control: proposal}],
    ]);
    bridge.close();
    await assert.rejects(port.read());
  });
}

test("no unoffered action, extra fields, wrong scalar, UTF-8 overrun or mutated limit leaves the page", async () => {
  let sent = 0;
  const {port} = adminBridge("settings", {async request() { sent++; return receipt(fixture); }}, assert.fail);
  const {drafts, proposals} = await port.read();
  assert.throws(() => proposals.push("close_round"));
  assert.throws(() => { drafts.edit_identity.name = 100; });
  for (const fields of [{}, {name: 6}, {name: "🌲".repeat(4)}, {name: "Name", path: "/tmp/x"}, {token: "x"}]) {
    await assert.rejects(port.draft(version, fixture.draft, fields));
  }
  await assert.rejects(port.draft(version, "unknown", {}));
  await assert.rejects(port.propose(version, "delete"));
  assert.equal(sent, 1);
});

test("malformed or wrong-scope receipts trigger host recovery without disclosing the failure", async () => {
  const valid = receipt(fixture);
  const payload = JSON.parse(valid.payload);
  const malformed = [{proposals: ["x", "x"]}, {drafts: {edit: {field: 40000}}}, {status: "unknown"},
    {display: "text"}, {extra: true}, {message: "x".repeat(1025)}];
  const replies = [{schema: "2"}, {area: "rounds"}, {snapshot: ""}, {payload: "x".repeat(262145)},
    ...malformed.map(update => ({payload: JSON.stringify({...payload, ...update})}))];
  for (const change of replies) {
    let failed = 0;
    const {port} = adminBridge("settings", {async request() { return {...valid, ...change}; }}, () => failed++);
    await assert.rejects(port.read(), /could not confirm/);
    assert.equal(failed, 1);
  }
});

test("repeated versions, concurrent requests and late results never restore old controls", async () => {
  let refused = 0;
  const repeated = adminBridge("settings", {async request() { return receipt(fixture); }}, () => refused++);
  await repeated.port.read();
  await assert.rejects(repeated.port.read());
  assert.equal(refused, 1);
  const late = Promise.withResolvers();
  const bridge = adminBridge("settings", {request: () => late.promise}, assert.fail);
  const read = bridge.port.read();
  await assert.rejects(bridge.port.read());
  bridge.close();
  late.resolve(receipt(fixture));
  await assert.rejects(read);
  await assert.rejects(bridge.port.propose(version, fixture.proposal));
});

test("a cancelled Mac offer refreshes the view without confirming or replaying a proposal", async () => {
  const calls = [];
  const {port} = adminBridge("settings", {async request(kind) {
    calls.push(kind);
    return kind === "admin_read" ? receipt(fixture, crypto.randomUUID()) : {offered: "native"};
  }}, assert.fail);
  const current = await port.read();
  const fresh = await port.propose(current.version, fixture.proposal);
  assert.equal(fresh.status, "ready");
  assert.notEqual(fresh.version, current.version);
  await assert.rejects(port.propose(current.version, fixture.proposal));
  assert.deepEqual(calls, ["admin_read", "admin_propose", "admin_read"]);
});

test("invalid UTF-8 lengths leave the same version editable, stale and refused replies are data", async () => {
  const sent = [];
  const bridge = adminBridge("storage", {async request(kind, fields) {
    sent.push([kind, fields.values]);
    const status = ["ready", "stale", "refused", "saved"][sent.length - 1];
    const reply = receipt(cases[1], crypto.randomUUID(), status);
    const drafts = {edit_retention: {keep: 10}, edit_text: {first: 32768, second: 32768}};
    reply.payload = JSON.stringify({...JSON.parse(reply.payload), drafts});
    return reply;
  }}, assert.fail);
  const {port} = bridge;
  const shown = await port.read();
  await assert.rejects(port.draft(shown.version, "edit_retention", {keep: "１２３４"}));
  const long = "a".repeat(32768);
  await assert.rejects(port.draft(shown.version, "edit_text", {first: long, second: long}));
  assert.equal(sent.length, 1);
  const stale = await port.draft(shown.version, "edit_retention", {keep: "35"});
  assert.equal(stale.status, "stale");
  await assert.rejects(port.propose(shown.version, "preview_prune"));
  const refused = await port.draft(stale.version, "edit_retention", {keep: "3"});
  assert.equal(refused.status, "refused");
  const recovered = await port.draft(refused.version, "edit_retention", {keep: "4"});
  assert.equal(recovered.status, "saved");
  assert.deepEqual(sent.map(([kind]) => kind), ["admin_read", "admin_draft", "admin_draft", "admin_draft"]);
  bridge.close();
});

function install(t, kind, area) {
  installDom();
  const events = new EventTarget();
  window.addEventListener = events.addEventListener.bind(events);
  const calls = [];
  const capabilities = {version: "1", start: {surface: "administration", area}, requests: operations};
  const previous = useHost({kind, capabilities, async request(name) { calls.push(name); }});
  window.__checklistHost = {version: 1, capabilities: ["admin_v1", ...operations], request: assert.fail};
  t.after(() => { useHost(null); });
  return {events, calls, capabilities: previous.capabilities};
}

test("a browser or unrelated desktop never opens administration, even with a forged fragment", async t => {
  const {calls, capabilities} = install(t, "web", "settings");
  window.location = {hash: "#surface=administration&area=settings"};
  assert.equal(await startAdmin(), false);
  capabilities.start.surface = "tickets";
  useHost({kind: "desktop", capabilities});
  assert.equal(await startAdmin(), false);
  assert.deepEqual(calls, []);
});

test("an incompatible host, unknown area or missing feature requests host recovery", async t => {
  for (const [area, change] of [["settings", {version: 2}], ["rounds", {capabilities: ["admin_v1"]}],
    ["__proto__", {}], ["missing", {}], ["storage", {}]]) {
    const {calls} = install(t, "desktop", area);
    Object.assign(window.__checklistHost, change);
    assert.equal(await startAdmin(), true);
    assert.deepEqual(calls, ["failed"]);
    assert.match(document.body.textContent, /Choose Retry in Checklist/);
  }
});

for (const {area} of cases) {
  test(`${area} mounts the real module, refreshes after reset and clears on pagehide`, async t => {
    const {events, calls, capabilities} = install(t, "desktop", area);
    document.head = {append(link) {
      assert.match(link.href, new RegExp("^workspace-admin-" + area + "-(style|page)\\.css$"));
      link.onload();
    }};
    const display = {title: "Private title", groups: [], sections: [], section: "home",
      summary: "Private summary", fields: {}, choices: {}, rows: [], state: "open"};
    window.__checklistHost.request = async (kind, fields) => {
      calls.push(kind);
      assert.deepEqual(fields, {area, schema: "1"});
      return {area, schema: "1", snapshot: crypto.randomUUID(),
        payload: JSON.stringify({display, drafts: {}, proposals: [], status: "ready", message: "Private notice"})};
    };
    let stream;
    useHost({kind: "desktop", capabilities, async request(kind) { calls.push(kind); },
      async fetch(path, {signal}) {
        assert.equal(path, "/v1/events");
        return new Response(new ReadableStream({start(controller) {
          stream = controller;
          signal.addEventListener("abort", () => stream.close());
        }}), {headers: {"Content-Type": "text/event-stream"}});
      }});
    try {
      assert.equal(await startAdmin(), true);
      await new Promise(resolve => setImmediate(resolve));
      assert.equal(document.body.querySelector("main").dataset.admin, area);
      assert.match(document.body.textContent, /Private/);
      stream.enqueue(new TextEncoder().encode("event: reset\nid: view_1\n\n"));
      await new Promise(resolve => setImmediate(resolve));
      assert.deepEqual(calls, ["admin_read", "admin_read"]);
    } finally {
      events.dispatchEvent(new Event("pagehide"));
    }
    assert.equal(document.body.textContent, "");
    assert.equal(window.__checklistPage, undefined);
  });
}
