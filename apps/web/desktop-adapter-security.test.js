import assert from "node:assert/strict";
import {test} from "node:test";
import {
  PROTOCOL_VERSION,
  encodeBytesBase64,
  installDesktopAdapter,
} from "./desktop-adapter.js";

const VIEW = "11111111-2222-4333-8444-555555555555";
const UPLOAD_PATH = "/v1/web/projects/p1_70726f6a2d61/uploads/10000000-0000-4000-8000-000000000004";

function makeScope() {
  return {
    navigator: {platform: "Win32"},
    history: {replaceState() {}},
    addEventListener() {},
    removeEventListener() {},
    dispatchEvent() { return true; },
  };
}

function openReply(overrides = {}) {
  return {
    view: VIEW,
    version: PROTOCOL_VERSION,
    number: "1",
    chrome: "host",
    actions: [],
    start: {surface: "tickets", project: "proj-a"},
    place: "",
    capabilities: ["open_ticket"],
    requests: ["open_ticket"],
    ...overrides,
  };
}

test("encodeBytesBase64 handles UTF-8 strings, binary TypedArrays, ArrayBuffer, DataView, and Blob", async () => {
  // Non-Latin1 UTF-8 string (macOS modifier symbol, CJK, emoji) must encode via TextEncoder, never throw InvalidCharacterError.
  const utf8 = "⌘ 界 🚀";
  const encodedUtf8 = await encodeBytesBase64(utf8);
  assert.equal(Buffer.from(encodedUtf8, "base64").toString("utf8"), utf8);

  // Raw non-UTF-8 PNG header bytes.
  const pngBytes = new Uint8Array([0x00, 0xff, 0x89, 0x50, 0x4e, 0x47]);
  assert.equal(await encodeBytesBase64(pngBytes), "AP+JUE5H");

  // ArrayBuffer and sliced ArrayBufferView respect byteOffset and byteLength.
  assert.equal(await encodeBytesBase64(pngBytes.buffer), "AP+JUE5H");
  const sliceView = new DataView(pngBytes.buffer, 2, 4);
  assert.equal(await encodeBytesBase64(sliceView), Buffer.from([0x89, 0x50, 0x4e, 0x47]).toString("base64"));

  // Blob/File async arrayBuffer() path must preserve exact binary bytes (never silently emit 0 bytes).
  const blob = new Blob([pngBytes], {type: "image/png"});
  assert.equal(await encodeBytesBase64(blob), "AP+JUE5H");

  assert.equal(await encodeBytesBase64(null), "");
  await assert.rejects(encodeBytesBase64({notBytes: true}), TypeError);
});

test("deep-frozen capabilities prevent readOnly action escalation via checklistDesktop.capabilities.actions", async () => {
  const sent = [];
  const scope = makeScope();
  const installed = await installDesktopAdapter({
    view: VIEW,
    scope,
    readOnly: true,
    useHost: h => h,
    transport: async msg => {
      sent.push(msg);
      if (msg.operation === "open") return openReply({actions: []});
      return {view: VIEW, version: "1", number: msg.number, status: 200, body: "{}"};
    },
  });

  assert.ok(Object.isFrozen(scope.checklistDesktop.capabilities));
  assert.ok(Object.isFrozen(scope.checklistDesktop.capabilities.actions));
  assert.ok(Object.isFrozen(scope.checklistDesktop.capabilities.start));
  assert.ok(Object.isFrozen(scope.checklistDesktop.capabilities.capabilities));
  assert.ok(Object.isFrozen(scope.checklistDesktop.capabilities.requests));
  assert.throws(() => { scope.checklistDesktop.capabilities.actions.push("*"); }, TypeError);
  assert.throws(() => { scope.checklistDesktop.capabilities.start.surface = "admin"; }, TypeError);

  await assert.rejects(
    installed.host.write({method: "task_create", projectId: "proj-a", args: {}, commandId: "10000000-0000-4000-8000-000000000001"}),
    /Read only/,
  );
  await assert.rejects(
    installed.host.httpWrite({path: "/v1/auth/owner/enrollments", args: {}, commandId: "10000000-0000-4000-8000-000000000002"}),
    /Read only/,
  );
  await assert.rejects(
    installed.host.uploadBytes({path: UPLOAD_PATH, uploadToken: "tok", body: "hi"}),
    /Read only/,
  );
  assert.equal(sent.length, 1);
});

test("httpWrite and uploadBytes enforce host.js route/token allowlists and forward exact protocol v1 payloads", async () => {
  const sent = [];
  const scope = makeScope();
  const installed = await installDesktopAdapter({
    view: VIEW,
    scope,
    useHost: h => h,
    transport: async msg => {
      sent.push(msg);
      if (msg.operation === "open") return openReply({chrome: "app", actions: ["*"]});
      return {view: VIEW, version: "1", number: msg.number, status: 200, body: '{"ok":true}'};
    },
  });

  // Disallowed httpWrite paths must fail client-side before sending any IPC frame.
  for (const badPath of [
    "/v1/commands/task_create",
    "https://evil.example/v1/auth/owner/enrollments",
    "/v1/projects/proj-a/uploads?extra=1",
    "/v1/projects/proj-a/unknown",
  ]) {
    await assert.rejects(
      installed.host.httpWrite({path: badPath, projectId: "proj-a", args: {}, commandId: "10000000-0000-4000-8000-000000000003"}),
      /Unsupported Checklist owner write route/,
    );
  }

  // Disallowed uploadBytes paths or missing uploadToken must fail client-side.
  for (const bad of [
    {path: "https://evil.example/steal?sig=1", uploadToken: "tok"},
    {path: "/v1/web/projects/not-selector/uploads/10000000-0000-4000-8000-000000000004", uploadToken: "tok"},
    {path: "/v1/web/projects/p1_70726f6a2d61/uploads/not-a-uuid", uploadToken: "tok"},
    {path: UPLOAD_PATH, uploadToken: ""},
    {path: UPLOAD_PATH, uploadToken: null},
  ]) {
    await assert.rejects(
      installed.host.uploadBytes({...bad, body: new Uint8Array([1, 2])}),
      /Unsupported Checklist upload target/,
    );
  }
  assert.equal(sent.length, 1);

  // Valid uploadBytes with Blob + UTF-8 string emit exact protocol v1 keys matching Rust DesktopBridge.
  const blobRes = await installed.host.uploadBytes({
    path: UPLOAD_PATH,
    uploadToken: "upload-tok-1",
    contentType: "image/png",
    body: new Blob([new Uint8Array([0x00, 0xff, 0x89, 0x50, 0x4e, 0x47])]),
  });
  assert.equal(blobRes.status, 200);
  assert.deepEqual(Object.keys(sent.at(-1)).sort(), [
    "bytes_base64", "content_type", "number", "operation", "path", "upload_token", "version", "view",
  ]);
  assert.equal(sent.at(-1).operation, "uploadBytes");
  assert.equal(sent.at(-1).bytes_base64, "AP+JUE5H");

  const utf8Res = await installed.host.uploadBytes({
    path: UPLOAD_PATH,
    uploadToken: "upload-tok-2",
    contentType: "text/plain; charset=utf-8",
    body: "⌘ 界 🚀",
  });
  assert.equal(utf8Res.status, 200);
  assert.equal(Buffer.from(sent.at(-1).bytes_base64, "base64").toString("utf8"), "⌘ 界 🚀");
});
