import assert from "node:assert/strict";
import {test} from "node:test";
import {
  PROTOCOL_VERSION,
  createHostTransport,
  detectHostTransport,
  formatChangePayload,
  installDesktopAdapter,
  resolvePlatformModifier,
} from "./desktop-adapter.js";
import {WebHost, host as activeHost, useHost} from "./host.js";

const VIEW = "11111111-2222-4333-8444-555555555555";
const OTHER_VIEW = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";

function makeScope(extra = {}) {
  const listeners = new Map();
  const dispatched = [];
  const hashes = [];
  return {
    dispatched, hashes, listeners,
    navigator: {platform: "Win32"},
    history: {replaceState: (_state, _title, url) => hashes.push(url)},
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, new Set());
      listeners.get(type).add(fn);
    },
    removeEventListener(type, fn) {
      listeners.get(type)?.delete(fn);
    },
    dispatchEvent(event) {
      dispatched.push(event);
      for (const fn of [...(listeners.get(event.type) ?? [])]) fn(event);
      return true;
    },
    ...extra,
  };
}

function openReply(view, number, overrides = {}) {
  return {
    view, version: PROTOCOL_VERSION, number,
    chrome: "host", actions: [],
    start: {surface: "tickets", project: "p1"},
    place: '{"scroll":12}',
    capabilities: ["open_ticket"], requests: ["open_ticket", "typed"], ...overrides,
  };
}

test("detectHostTransport and resolvePlatformModifier handle wry, webkit, and webview2", () => {
  assert.equal(detectHostTransport({}), null);
  assert.equal(detectHostTransport({ipc: {postMessage() {}}}), "wry");
  assert.equal(detectHostTransport({webkit: {messageHandlers: {desktop: {postMessage() {}}}}}), "webkit");
  assert.equal(detectHostTransport({chrome: {webview: {postMessage() {}}}}), "webview2");
  assert.equal(
    detectHostTransport({ipc: {postMessage() {}}, webkit: {messageHandlers: {desktop: {postMessage() {}}}}}),
    "wry",
  );
  assert.equal(resolvePlatformModifier({modifier: "⌘"}, null, {navigator: {platform: "Win32"}}), "⌘");
  assert.equal(resolvePlatformModifier({modifier: "Ctrl"}, null, {navigator: {platform: "MacIntel"}}), "Ctrl");
  assert.equal(resolvePlatformModifier({}, {modifier: "Ctrl"}, {navigator: {platform: "MacIntel"}}), "Ctrl");
  assert.equal(resolvePlatformModifier({}, null, {navigator: {platform: "MacIntel"}}), "⌘");
  assert.equal(resolvePlatformModifier({}, null, {navigator: {platform: "Linux x86_64"}}), "Ctrl");
  assert.throws(() => createHostTransport({scope: {}, view: VIEW}), /Unsupported desktop host transport/);
});

test("formatChangePayload keeps valid ticket hints and drops invalid or oversized IDs", () => {
  const valid = formatChangePayload({project: "p", classes: ["tickets", "history"], kind: "task", id: "t-42"});
  assert.deepEqual(valid, {project_id: "p", projection: "tickets", projections: ["tickets", "history"], tickets: [{id: "t-42"}]});
  const ok510 = formatChangePayload({project: "p", classes: ["tickets"], kind: "ticket", id: "界".repeat(170)});
  assert.deepEqual(ok510.tickets, [{id: "界".repeat(170)}]);
  for (const id of [null, undefined, "*", "", "a,b", "a\nb", "界".repeat(171)]) {
    assert.deepEqual(formatChangePayload({project: "p", classes: ["tickets"], kind: "task", id}), {project_id: "p", projection: "tickets"});
  }
  assert.deepEqual(
    formatChangePayload({project: "p", classes: ["tickets"], kind: "attachment", id: "49"}),
    {project_id: "p", projection: "tickets"},
  );
  assert.deepEqual(
    formatChangePayload({project: "p", classes: ["history"], kind: "task", id: "49"}),
    {project_id: "p", projection: "history"},
  );
});

test("wry IPC binding correlates JSON string requests, ignores foreign replies, and cleans up on close", async () => {
  const sent = [];
  const scope = makeScope({
    navigator: {platform: "Linux x86_64"},
    ipc: {
      postMessage(raw) {
        assert.equal(typeof raw, "string");
        const msg = JSON.parse(raw);
        sent.push(msg);
        queueMicrotask(() => {
          // Foreign view and wrong version must be ignored before the real reply arrives.
          scope.checklistDesktop.reply({view: OTHER_VIEW, version: "1", number: msg.number, status: 500});
          scope.checklistDesktop.reply({view: VIEW, version: "2", number: msg.number, status: 500});
          if (msg.operation === "open") {
            scope.checklistDesktop.reply(JSON.stringify(openReply(VIEW, msg.number, {chrome: "app", actions: ["*"]})));
          } else if (msg.operation === "read") {
            scope.dispatchEvent(new CustomEvent("checklistDesktopReply", {
              detail: {view: VIEW, version: "1", number: msg.number, status: 200, etag: '"e1"', body: '{"data":{"ok":true}}'},
            }));
          } else if (msg.operation === "command") {
            scope.checklistDesktop.reply({
              view: VIEW, version: "1", number: msg.number, status: 200,
              body: JSON.stringify({command_id: msg.command_id, status: "succeeded", result: {method: msg.method}}),
            });
          } else if (msg.operation === "fail_me") {
            scope.checklistDesktop.reply({view: VIEW, version: "1", number: msg.number, error: "Denied by host"});
          }
        });
      },
    },
  });

  let installedHost = null;
  const result = await installDesktopAdapter({view: VIEW, scope, useHost: h => { installedHost = h; return h; }});
  assert.equal(result.desktop.transportKind, "wry");
  const original = Object.freeze({method: "task_create", proof_kind: "browser_authelia_session"});
  const core = {decodeCommandReceipt(text, policy) {
    assert.equal(text, "receipt");
    assert.deepEqual(JSON.parse(policy), {method: original.method, proof_kind: "owner_device"});
    return '{"ok":true}';
  }};
  assert.deepEqual(installedHost.decodeReceipt(core, "receipt", original), {ok: true});
  assert.equal(scope.__checklistHost.modifier, "Ctrl");
  assert.deepEqual(scope.hashes, ["#project=p1&surface=tickets"]);
  assert.equal(installedHost.capabilities.chrome, "app");
  assert.equal(installedHost.capabilities.readOnly, false);

  const readRes = await installedHost.fetch("/v1/projects", {headers: {"If-None-Match": '"e0"'}});
  assert.equal(readRes.status, 200);
  assert.equal(readRes.headers.get("etag"), '"e1"');
  assert.equal(await readRes.text(), '{"data":{"ok":true}}');
  assert.equal(sent[1].validator, '"e0"');

  // Full owner command parity (no 4-command cap): task_create, project_edit, media_decide all pass through.
  for (const method of ["task_create", "project_edit", "media_decide", "triage_orchestrate"]) {
    const cmdRes = await installedHost.write({
      method, projectId: "p1", args: {title: "Ship"}, commandId: "10000000-0000-4000-8000-000000000001",
    });
    assert.equal(cmdRes.status, 200);
    assert.equal(JSON.parse(await cmdRes.text()).result.method, method);
  }
  await assert.rejects(
    installedHost.write({method: "codex_thread_start", projectId: "p1", args: {}, commandId: "id"}),
    /Unsupported Checklist owner command/,
  );
  await assert.rejects(result.desktop.request("fail_me"), /Denied by host/);

  // Unanswered request rejects cleanly on close and listeners are detached.
  const hanging = result.desktop.request("never_answered");
  result.close();
  await assert.rejects(hanging, /Page closed/);
  assert.equal(scope.listeners.get("checklistDesktopReply")?.size ?? 0, 0);
});

test("macOS WKWebView Promise binding preserves read-only enforcement, port checks, and overview preload", async t => {
  t.after(() => useHost(null));
  const sent = [];
  let webCoreLoaded = 0;
  const scope = makeScope({
    navigator: {platform: "MacIntel"},
    webkit: {
      messageHandlers: {
        desktop: {
          async postMessage(msg) {
            sent.push(msg);
            if (msg.operation === "open") {
              return openReply(VIEW, msg.number, {start: {surface: "overview", project: "p1"}, actions: []});
            }
            if (msg.operation === "typed") return {view: VIEW, version: "1", number: msg.number, state: "held"};
            if (msg.operation === "place") return {view: VIEW, version: "1", number: msg.number};
            return {view: VIEW, version: "1", number: msg.number, status: 304, etag: '"same"'};
          },
        },
      },
    },
  });

  const installed = await installDesktopAdapter({
    view: VIEW, scope, readOnly: true,
    loadRead: async () => ({loadWebCore: () => { webCoreLoaded += 1; }}),
  });
  assert.equal(installed.desktop.transportKind, "webkit");
  assert.equal(installed.desktop.capabilities.readOnly, true);
  assert.equal(activeHost(), installed.host);
  assert.equal(scope.__checklistHost.modifier, "⌘");
  assert.deepEqual(scope.__checklistHost.capabilities, ["chrome", "place", "open_ticket"]);
  assert.equal(webCoreLoaded, 1);

  // Read-only enforcement blocks POST, write, httpWrite, and uploadBytes when actions is empty.
  await assert.rejects(installed.host.fetch("/v1/commands/task_create", {method: "POST", body: "{}"}), /Read only/);
  await assert.rejects(installed.host.write({method: "message_send", projectId: "p1", args: {}, commandId: "id"}), /Read only/);
  await assert.rejects(installed.host.httpWrite({path: "/v1/auth/owner/enrollments", args: {}, commandId: "id"}), /Read only/);
  await assert.rejects(installed.host.uploadBytes({path: "/v1/web/projects/p1_70/uploads/1", uploadToken: "t", body: "hi"}), /Read only/);

  const notModified = await installed.host.fetch("/v1/projects", {headers: {"If-None-Match": '"same"'}});
  assert.equal(notModified.status, 304);

  // Port bridge allows declared requests + place, coerces null to "", and rejects unknown/non-string fields.
  const typed = await scope.__checklistHost.request("typed", {field: "q", value: null});
  assert.equal(typed.state, "held");
  assert.equal(sent.at(-1).value, "");
  await scope.__checklistHost.request("place", {place: "{}"});
  await assert.rejects(scope.__checklistHost.request("unknown_op", {}), /Unknown request/);
  await assert.rejects(scope.__checklistHost.request("typed", {field: 123}), /Invalid field/);
  useHost(null);
  assert.ok(activeHost() instanceof WebHost);
});

test("Windows WebView2 binding correlates messages, streams SSE events, and unsubscribes on abort", async () => {
  const sent = [];
  const webviewListeners = new Set();
  const emitWebView = data => { for (const fn of [...webviewListeners]) fn({data}); };
  const scope = makeScope({
    navigator: {platform: "Win32"},
    chrome: {
      webview: {
        addEventListener(type, fn) { if (type === "message") webviewListeners.add(fn); },
        removeEventListener(type, fn) { if (type === "message") webviewListeners.delete(fn); },
        postMessage(msg) {
          sent.push(msg);
          queueMicrotask(() => {
            if (msg.operation === "open") {
              emitWebView(openReply(VIEW, msg.number, {actions: ["task_create", "human_request_answer"]}));
            } else if (msg.operation === "subscribe" || msg.operation === "unsubscribe" || msg.operation === "forgot") {
              emitWebView({view: VIEW, version: "1", number: msg.number});
            } else if (msg.operation === "read") {
              emitWebView({view: VIEW, version: "1", number: msg.number, status: 200, body: '{"data":{}}'});
            }
          });
        },
      },
    },
  });

  const installed = await installDesktopAdapter({view: VIEW, scope, useHost: h => h});
  assert.equal(installed.desktop.transportKind, "webview2");
  assert.equal(scope.__checklistHost.modifier, "Ctrl");

  // Explicit allowlist allows listed owner commands and refuses unlisted ones.
  await assert.rejects(
    installed.host.write({method: "project_edit", projectId: "p1", args: {}, commandId: "id"}),
    /Unsupported Checklist owner command/,
  );
  const queryRes = await installed.host.ownerQuery("integration_providers", {limit: "10"});
  assert.equal(queryRes.status, 200);
  assert.equal(sent.at(-1).path, "/v1/queries/integration_providers?limit=10");

  // Open SSE stream, verify Last-Event-ID, push change + heartbeat + reset via WebView2 message channel, then abort.
  const controller = new AbortController();
  const sse = await installed.host.fetch("/v1/events", {
    headers: {"Last-Event-ID": "view_4"},
    signal: controller.signal,
  });
  assert.equal(sse.headers.get("content-type"), "text/event-stream");
  assert.equal(sent.find(m => m.operation === "subscribe")?.after, "view_4");

  const reader = sse.body.getReader();
  const decoder = new TextDecoder();
  emitWebView({view: OTHER_VIEW, type: "change", project: "p", classes: ["tickets"], kind: "task", id: "9", sequence: 1});
  emitWebView({view: VIEW, type: "change", project: "p1", classes: ["tickets"], kind: "task", id: "t1", sequence: 5});
  emitWebView({view: VIEW, type: "heartbeat", sequence: 5});
  emitWebView({view: VIEW, type: "reset", sequence: 6});

  const first = decoder.decode((await reader.read()).value);
  const second = decoder.decode((await reader.read()).value);
  const third = decoder.decode((await reader.read()).value);
  assert.match(first, /^event: change\nid: view_5\ndata: \{"project_id":"p1","projection":"tickets","tickets":\[\{"id":"t1"\}\]\}\n\n$/);
  assert.equal(second, "event: heartbeat\nid: view_5\n\n");
  assert.equal(third, "event: reset\nid: view_6\n\n");
  assert.equal(scope.dispatched.filter(e => e.type === "checklistChange").length, 1);
  assert.equal(scope.dispatched[0].detail.id, "t1");

  controller.abort();
  await new Promise(resolve => setTimeout(resolve, 10));
  assert.equal(sent.filter(m => m.operation === "unsubscribe").length, 1);
  installed.close();
  assert.equal(webviewListeners.size, 0);
});

test("protocol v1 rejects wrong view, number, version, or readOnly write capabilities and reports failed", async () => {
  for (const [label, badOpen] of [
    ["wrong view", {view: OTHER_VIEW, version: "1", number: "1", chrome: "host", actions: [], start: {}}],
    ["wrong version", {view: VIEW, version: "2", number: "1", chrome: "host", actions: [], start: {}}],
    ["wrong number", {view: VIEW, version: "1", number: "9", chrome: "host", actions: [], start: {}}],
    ["wrong chrome", openReply(VIEW, "1", {chrome: "browser"})],
    ["non-empty actions in readOnly", openReply(VIEW, "1", {actions: ["message_send"]})],
    ["denied host command in actions", openReply(VIEW, "1", {actions: ["codex_thread_start"]})],
  ]) {
    const sent = [];
    const scope = makeScope();
    const res = await installDesktopAdapter({
      view: VIEW,
      scope,
      readOnly: label === "non-empty actions in readOnly",
      useHost: h => h,
      transport: async msg => {
        sent.push(msg);
        if (msg.operation === "open") return badOpen;
        return {view: VIEW, version: "1", number: msg.number};
      },
    });
    assert.equal(res, null, label);
    assert.equal(sent.at(-1)?.operation, "failed", label);
  }
});

test("custom configure hook replaces default __checklistHost and supports POST /v1/commands passthrough", async () => {
  const sent = [];
  const scope = makeScope();
  let configured = false;
  const installed = await installDesktopAdapter({
    view: VIEW,
    scope,
    modifier: "Ctrl",
    useHost: h => h,
    configure({capabilities, request, modifier}) {
      configured = true;
      assert.equal(modifier, "Ctrl");
      assert.equal(capabilities.start.project, "p1");
      assert.equal(typeof request, "function");
    },
    transport: async msg => {
      sent.push(msg);
      if (msg.operation === "open") return openReply(VIEW, msg.number, {actions: ["*"]});
      return {view: VIEW, version: "1", number: msg.number, status: 200, body: '{"ok":true}'};
    },
  });
  assert.equal(configured, true);
  assert.equal(scope.__checklistHost, undefined);

  const cmd = await installed.host.fetch("/v1/commands/epic_create", {
    method: "POST",
    body: JSON.stringify({project_id: "p1", args: {name: "E1"}, command_id: "10000000-0000-4000-8000-000000000002"}),
  });
  assert.equal(cmd.status, 200);
  const last = sent.at(-1);
  assert.equal(last.operation, "command");
  assert.equal(last.method, "epic_create");
  assert.equal(last.project_id, "p1");
  assert.equal(last.command_id, "10000000-0000-4000-8000-000000000002");

  const httpWrite = await installed.host.httpWrite({
    path: "/v1/projects/p1/uploads", projectId: "p1", args: {bytes: 4}, commandId: "10000000-0000-4000-8000-000000000003",
  });
  assert.equal(httpWrite.status, 200);
  assert.equal(sent.at(-1).operation, "httpWrite");

  const upload = await installed.host.uploadBytes({
    path: "/v1/web/projects/p1_70/uploads/10000000-0000-4000-8000-000000000004",
    uploadToken: "tok",
    body: new Uint8Array([104, 105]),
  });
  assert.equal(upload.status, 200);
  assert.equal(sent.at(-1).operation, "uploadBytes");
  assert.equal(sent.at(-1).bytes_base64, "aGk=");
});

test("desktop media responses decode arbitrary binary bytes and retain content metadata", async t => {
  const media = {bytes_base64: "AP+JUE5H", body: "ignored", type: "image/png", status: 200, etag: '"png"'};
  const installed = await installDesktopAdapter({view: VIEW, scope: makeScope(), useHost: h => h,
    transport: msg => msg.operation === "open" ? openReply(VIEW, msg.number) : {...msg, ...media}});
  t.after(installed.close);
  const read = () => installed.host.fetch("/v1/media/item");
  const response = await read(), expected = Uint8Array.of(0, 255, 137, 80, 78, 71);
  assert.equal(response.headers.get("etag"), media.etag);
  assert.equal(response.headers.get("content-type"), media.type);
  assert.deepEqual(new Uint8Array(await response.arrayBuffer()), expected);
  assert.deepEqual(new Uint8Array(await (await (await read()).blob()).arrayBuffer()), expected);
  assert.deepEqual(await (await read()).bytes(), expected);
  assert.equal(await (await read()).text(), new TextDecoder().decode(expected));
  media.bytes_base64 = "";
  assert.equal((await (await read()).arrayBuffer()).byteLength, 0);
  media.bytes_base64 = "invalid!!!";
  await assert.rejects(read());
});
