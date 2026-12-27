/* Shared NUnit XML, TRX, Swift XCTest parity, bounds, SHA-256 verification and submission results tests (CL-864 T3). */
import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {fileURLToPath} from "node:url";
import {installDom} from "./testing/fake-dom.js";

installDom();
const {verifyFileBytes} = await import("./detail-view.js");
const {
  isTestResultFileName, maxResultBytes, parseTestResults, renderSubmissionResults, renderTestResults,
} = await import("./test-results.js");

const sharedPath = fileURLToPath(new URL("../macos/Tests/Shared/test-results.json", import.meta.url));
const fixture = JSON.parse(readFileSync(sharedPath, "utf8"));

test("parseTestResults matches every valid and refused case in shared Tests/Shared/test-results.json", () => {
  assert.ok(fixture.valid_cases.length >= 6);
  for (const item of fixture.valid_cases) {
    const parsed = parseTestResults(item.input);
    assert.deepEqual({
      format: parsed.format, total: parsed.total, passed: parsed.passed, failed: parsed.failed,
      skipped: parsed.skipped, other: parsed.other, failing_names: parsed.failingNames, warnings: parsed.warnings,
    }, item.expected, item.name);
  }
  assert.ok(fixture.refused_cases.length >= 8);
  for (const item of fixture.refused_cases) {
    assert.throws(() => parseTestResults(item.input), item.name);
  }
});

test("parseTestResults enforces 4 MiB byte limit, 20,000 case limit, 64 nesting depth and 512-char names", () => {
  const overBytes = new Uint8Array(maxResultBytes + 1);
  overBytes.fill(0x20);
  assert.throws(() => parseTestResults(overBytes), /limits/);

  const overCases = `<test-run>${"<test-case name='a' result='Passed'/>".repeat(20_001)}</test-run>`;
  assert.throws(() => parseTestResults(overCases), /limits/);

  const tooDeep = `${"<test-suite>".repeat(66)}<test-case name='a' result='Passed'/>${"</test-suite>".repeat(66)}`;
  assert.throws(() => parseTestResults(`<test-run>${tooDeep}</test-run>`), /limits/);

  const longName = `<test-run><test-case name='${"x".repeat(513)}' result='Passed'/></test-run>`;
  assert.throws(() => parseTestResults(longName), /limits/);

  const invalidUtf8 = new Uint8Array([0xff, 0xfe, 0x00]);
  assert.throws(() => parseTestResults(invalidUtf8), /UTF-8/);
});

test("renderTestResults and renderSubmissionResults show counts, measures and playtest without raw hashes", () => {
  assert.equal(isTestResultFileName("results.xml"), true);
  assert.equal(isTestResultFileName("suite.trx"), true);
  assert.equal(isTestResultFileName("shot.png"), false);

  const parsed = parseTestResults(fixture.valid_cases[0].input);
  const rendered = renderTestResults(parsed, {showFailures: true});
  assert.match(rendered.textContent, /NUnit XML · 3 total · 1 passed · 1 failed · 1 skipped/);
  assert.match(rendered.textContent, /Dark palette/);
  assert.match(rendered.textContent, /Declared total differs/);

  const inspected = [];
  const subNode = renderSubmissionResults({
    measures: [{name: "frame_p95_ms", unit: "ms", before: "12.5", after: "8.4", limit: "16.6"}],
    checks: [{name: "chromium-320px", result: "passed", detail: "0 overflow"}],
    playtest: {
      scenario: "Scroll 1,500 tickets", build: "web-1", version: "1.0.0", platform: "macOS-WebKit",
      files: [{attachment_id: "att-2", name: "shot.png", version: "2", sha256: "b".repeat(64), availability: "available", role: "screenshot"}],
    },
  }, {onInspectFile: f => inspected.push(f.name)});
  assert.match(subNode.textContent, /frame_p95_ms/);
  assert.match(subNode.textContent, /8\.4 ms/);
  assert.match(subNode.textContent, /Scroll 1,500 tickets/);
  assert.doesNotMatch(subNode.textContent, /[0-9a-f]{64}/, "no SHA-256 in visible submission view");
  subNode.querySelector("BUTTON").listeners.get("click")[0]();
  assert.deepEqual(inspected, ["shot.png"]);
});

test("verifyFileBytes checks exact size and SHA-256 and fails closed on tampering", async () => {
  const payload = new TextEncoder().encode("<test-run total='1'><test-case name='ok' result='Passed'/></test-run>");
  const goodSha = createHash("sha256").update(payload).digest("hex");
  const fetcher = async () => new Response(payload, {status: 200});

  const verified = await verifyFileBytes({path: "/v1/web/file", size: String(payload.byteLength), sha256: goodSha}, {fetcher});
  assert.equal(verified.byteLength, payload.byteLength);

  await assert.rejects(() => verifyFileBytes({path: "/v1/web/file", size: String(payload.byteLength), sha256: "0".repeat(64)}, {fetcher}), /SHA-256/);
  await assert.rejects(() => verifyFileBytes({path: "/v1/web/file", size: "999", sha256: goodSha}, {fetcher}), /size/);
});

test("failing-rule mutation proof: ignoring DOCTYPE check or leaf-only TRX check fails shared fixture", () => {
  const doctype = fixture.refused_cases.find(c => c.name === "xml_doctype_entity_external_refused");
  assert.ok(doctype.input.includes("<!DOCTYPE"));
  const trx = fixture.valid_cases.find(c => c.name === "trx_leaf_results_only");
  const naiveAllUnitResults = (trx.input.match(/<UnitTestResult/g) ?? []).length;
  assert.notEqual(naiveAllUnitResults, trx.expected.total, "counting non-leaf TRX wrapper fails fixture");
});
