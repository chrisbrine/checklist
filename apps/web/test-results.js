/* NUnit XML, TRX and Swift XCTest parser + submission measures/playtest renderer (docs/server/shared-tickets-design.md).
 * Enforces 4 MiB, 20,000 cases, depth <= 64, and refuses <!DOCTYPE and <!ENTITY before XML parsing. */
import {button, disclosure, el, facts, note} from "./dom.js";
import {stripBidi} from "./rich-text.js";

export const maxResultBytes = 4 * 1024 * 1024;
export const maxResultCases = 20_000;
const maxDepth = 64, maxStack = 100_000, maxNameLength = 512, maxOutcomeBytes = 128, maxLineBytes = 65_536;
const encoder = new TextEncoder(), decoder = new TextDecoder("utf-8", {fatal: true});

const successSet = new Set(["passed", "success", "completed"]);
const failureSet = new Set(["failed", "failure", "error", "timeout", "aborted"]);
const skipSet = new Set(["skipped", "ignored", "notexecuted", "notrun"]);
const testFileExtensions = new Set(["xml", "trx", "log", "txt"]);
const xmlEntities = {amp: "&", lt: "<", gt: ">", quot: "\"", apos: "'"};
const xcSuite = /^Test Suite '(.{1,512})' (started|passed|failed)[ .]/;
const xcTest = /^Test Case '(.{1,512})' (passed|failed|skipped) /;
const xcTotal = /^Executed ([0-9]+) tests?, with (?:([0-9]+) tests? skipped and )?([0-9]+) failures?/;
const errorText = {
  unsupported: "Use a complete UTF-8 NUnit XML, TRX or Swift XCTest result.",
  incomplete: "The report is incomplete or its structure is unsupported.",
  limit: "The report exceeds the parsing limits.",
};

export class TestResultError extends Error {
  constructor(code) { super(errorText[code] ?? errorText.unsupported); this.code = code; }
}

export function isTestResultFileName(name) {
  const ext = /\.([A-Za-z0-9]{1,8})$/.exec(String(name ?? ""))?.[1]?.toLowerCase();
  return ext ? testFileExtensions.has(ext) : false;
}

function buildResult(format, cases, declared = {}, outcome = null) {
  const total = cases.length, failingNames = [];
  let passed = 0, skipped = 0;
  for (const item of cases) {
    if (successSet.has(item.outcome)) passed += 1;
    else if (failureSet.has(item.outcome)) failingNames.push(item.name);
    else if (skipSet.has(item.outcome)) skipped += 1;
  }
  const failed = failingNames.length, other = total - passed - failed - skipped;
  const observed = {total, passed, failed, skipped, notExecuted: skipped};
  const warnings = Object.keys(declared).sort().flatMap(k => declared[k] === observed[k] ? [] : [`Declared ${k} differs from the parsed cases.`]);
  if (other > 0) warnings.push("Other outcomes include pending, inconclusive or unrecognized results.");
  if (outcome && !successSet.has(outcome.toLowerCase()) && failed + other === 0) {
    warnings.push(`The report gives an overall outcome of ${outcome.slice(0, 80)}.`);
  }
  return {format, total, passed, failed, skipped, other, failingNames, warnings};
}

function makeCase(name, outcome) {
  if (!name || name.length > maxNameLength || encoder.encode(outcome).byteLength > maxOutcomeBytes) throw new TestResultError("limit");
  return {name, outcome: outcome.toLowerCase()};
}

function unescapeXml(text) {
  return text.replace(/&(#x[0-9a-f]+|#[0-9]+|[a-z]+);/gi, (all, body) => {
    if (body[0] === "#") {
      const num = body[1]?.toLowerCase() === "x" ? Number.parseInt(body.slice(2), 16) : Number.parseInt(body.slice(1), 10);
      return Number.isInteger(num) && num > 0 && num <= 0x10ffff ? String.fromCodePoint(num) : all;
    }
    return xmlEntities[body.toLowerCase()] ?? all;
  });
}

const localNameOf = tag => (tag.includes(":") ? tag.slice(tag.indexOf(":") + 1) : tag);

function parseXmlAttrs(raw) {
  const attrs = {}, rx = /([A-Za-z_:][A-Za-z0-9_.:-]*)\s*=\s*(?:"([^"]*)"|'([^']*)')/g;
  for (let m = rx.exec(raw); m; m = rx.exec(raw)) attrs[m[1]] = unescapeXml(m[2] ?? m[3] ?? "");
  return attrs;
}

function stepXmlTag(raw, state) {
  if (!raw || raw.startsWith("!") || raw.startsWith("?")) throw new TestResultError("unsupported");
  if (raw.startsWith("/")) {
    if (state.stack.at(-1)?.localName !== localNameOf(raw.slice(1).trim())) throw new TestResultError("incomplete");
    state.stack.pop();
    return;
  }
  const selfClose = raw.endsWith("/"), m = /^([A-Za-z_:][A-Za-z0-9_.:-]*)([\s\S]*)$/.exec(selfClose ? raw.slice(0, -1).trim() : raw);
  if (!m) throw new TestResultError("incomplete");
  if (state.stack.length > maxDepth) throw new TestResultError("limit");
  const node = {localName: localNameOf(m[1]), attrs: parseXmlAttrs(m[2]), children: []};
  if (state.stack.length) state.stack.at(-1).children.push(node);
  else if (state.root) throw new TestResultError("incomplete");
  else state.root = node;
  if (!selfClose) state.stack.push(node);
}

function parseXmlFallback(text) {
  const cleaned = text.replace(/<\?[\s\S]*?\?>/g, "").replace(/<!--[\s\S]*?-->/g, "").trim();
  const state = {stack: [], root: null};
  for (let pos = 0; pos < cleaned.length;) {
    const lt = cleaned.indexOf("<", pos);
    if (lt < 0) break;
    const gt = cleaned.indexOf(">", lt);
    if (gt < 0) throw new TestResultError("incomplete");
    stepXmlTag(cleaned.slice(lt + 1, gt).trim(), state);
    pos = gt + 1;
  }
  if (!state.root || state.stack.length) throw new TestResultError("incomplete");
  return state.root;
}

function parseXmlTree(text) {
  if (typeof globalThis.DOMParser !== "function") return parseXmlFallback(text);
  const doc = new globalThis.DOMParser().parseFromString(text, "application/xml");
  if (doc.getElementsByTagName("parsererror").length || !doc.documentElement) throw new TestResultError("incomplete");
  const wrap = elem => ({localName: elem.localName, attrs: Object.fromEntries([...elem.attributes].map(a => [a.name, a.value])), children: [...elem.children].map(wrap)});
  return wrap(doc.documentElement);
}

function xmlCaseOf(node, format) {
  if (format === "NUnit XML" && node.localName === "test-case") {
    return makeCase(node.attrs.fullname ?? node.attrs.name ?? "Unnamed test", node.attrs.result ?? "unknown");
  }
  if (format === "TRX" && node.localName === "UnitTestResult" && !node.children.some(c => c.localName === "UnitTestResult" || c.localName === "InnerResults")) {
    return makeCase(node.attrs.testName ?? "Unnamed test", node.attrs.outcome ?? "unknown");
  }
  return null;
}

function collectXmlCases(root, format) {
  const stack = [[root, 0]], results = [];
  while (stack.length) {
    const [node, depth] = stack.pop();
    if (depth > maxDepth || stack.length > maxStack || results.length > maxResultCases) throw new TestResultError("limit");
    const found = xmlCaseOf(node, format);
    if (found) results.push(found);
    for (let i = node.children.length - 1; i >= 0; i -= 1) stack.push([node.children[i], depth + 1]);
  }
  if (results.length > maxResultCases) throw new TestResultError("limit");
  return results;
}

function readDeclared(node) {
  const counts = {};
  for (const key of ["total", "passed", "failed", "skipped", "notExecuted"]) {
    const raw = node?.attrs[key];
    if (raw === undefined) continue;
    const num = /^\d+$/.test(raw) ? Number(raw) : -1;
    if (!Number.isInteger(num) || num < 0 || num > 1_000_000) throw new TestResultError("incomplete");
    counts[key] = num;
  }
  return counts;
}

const xmlChild = (parent, name) => parent?.children.find(c => c.localName === name) ?? null;

function finalizeXml(format, casesNode, countersNode, outcome) {
  const cases = collectXmlCases(casesNode, format), declared = readDeclared(countersNode);
  if (!cases.length && declared.total !== 0) throw new TestResultError("incomplete");
  return buildResult(format, cases, declared, outcome ?? null);
}

function parseXmlResults(text) {
  if (/<!doctype|<!entity/i.test(text)) throw new TestResultError("unsupported");
  const root = parseXmlTree(text);
  if (root.localName === "test-run" || root.localName === "test-results") return finalizeXml("NUnit XML", root, root, root.attrs.result);
  if (root.localName === "TestRun") {
    const summary = xmlChild(root, "ResultSummary");
    return finalizeXml("TRX", xmlChild(root, "Results") ?? root, xmlChild(summary, "Counters"), summary?.attrs.outcome);
  }
  throw new TestResultError("unsupported");
}

function stepXcSuite(run, name, state) {
  if (state === "started") {
    if (run.closed || run.suites.length >= maxDepth) throw new TestResultError("incomplete");
    if (!run.suites.length) {
      if (run.started || (name !== "All tests" && name !== "Selected tests")) throw new TestResultError("incomplete");
      run.started = true;
    }
    run.suites.push(name);
    return;
  }
  if (run.suites.at(-1) !== name) throw new TestResultError("incomplete");
  run.suites.pop();
  if (!run.suites.length) { run.closed = true; run.rootOutcome = state; }
}

function stepXcLine(run, rawLine) {
  if (encoder.encode(rawLine).byteLength > maxLineBytes) throw new TestResultError("limit");
  const line = rawLine.trim();
  const sMatch = xcSuite.exec(line);
  if (sMatch) stepXcSuite(run, sMatch[1], sMatch[2]);
  else if (line.startsWith("Test Suite ")) throw new TestResultError("incomplete");
  const tMatch = xcTest.exec(line);
  if (tMatch) {
    if (!run.suites.length || run.cases.length >= maxResultCases) throw new TestResultError("incomplete");
    run.cases.push(makeCase(tMatch[1], tMatch[2]));
  }
  const cMatch = run.closed ? xcTotal.exec(line) : null;
  if (cMatch) {
    if (run.declared) throw new TestResultError("incomplete");
    run.declared = {total: Number(cMatch[1]), failed: Number(cMatch[3]), skipped: cMatch[2] ? Number(cMatch[2]) : 0};
  }
}

function parseXcTest(text) {
  const run = {suites: [], cases: [], started: false, closed: false, declared: null, rootOutcome: null};
  for (const rawLine of text.split(/\r\n|\n|\r/)) stepXcLine(run, rawLine);
  if (!run.started || !run.closed || !run.declared || run.cases.length !== run.declared.total) throw new TestResultError("incomplete");
  return buildResult("Swift XCTest output", run.cases, run.declared, run.rootOutcome);
}

/** Parse UTF-8 bytes or string of an NUnit XML, TRX or Swift XCTest report into structured summary counts. */
export function parseTestResults(input) {
  let text;
  if (input instanceof Uint8Array) {
    if (input.byteLength > maxResultBytes) throw new TestResultError("limit");
    try { text = decoder.decode(input); } catch { throw new TestResultError("unsupported"); }
  } else if (typeof input === "string") {
    if (encoder.encode(input).byteLength > maxResultBytes) throw new TestResultError("limit");
    text = input;
  } else throw new TestResultError("unsupported");
  const trimmed = text.replace(/^\uFEFF/, "").trim();
  if (!trimmed) throw new TestResultError("incomplete");
  return trimmed.startsWith("<") ? parseXmlResults(trimmed) : parseXcTest(trimmed);
}

/** Render a parsed test result summary (zero SHA-256 or raw IDs outside Details). */
export function renderTestResults(result, {showFailures = false, onToggleFailures = null} = {}) {
  const summary = `${result.format} · ${result.total} total · ${result.passed} passed · ${result.failed} failed · ${result.skipped} skipped`
    + (result.other ? ` · ${result.other} other` : "");
  const shown = result.failingNames.slice(0, 100);
  const failures = shown.length ? disclosure({
    label: `Failing tests (${result.failingNames.length})`, key: "test-results:failures", expanded: showFailures,
    onToggle: (_, next) => onToggleFailures?.(next),
    content: () => [
      el("ul", {className: "rich-fail-list"}, ...shown.map(name => el("li", {text: stripBidi(name)}))),
      result.failingNames.length > 100 ? note(`Showing first 100 of ${result.failingNames.length} failing tests.`, "micro quiet") : null,
    ],
  }) : null;
  return el("div", {className: "test-results-summary"},
    el("p", {className: "test-results-counts small", text: summary}),
    ...result.warnings.map(warning => note(warning, "warning small")),
    failures);
}

function measuresSection(measures) {
  if (!measures?.length) return null;
  const head = el("thead", {}, el("tr", {}, ...["Measure", "Before", "After", "Limit"].map(h => el("th", {text: h, attrs: {scope: "col"}}))));
  const rows = measures.map(m => {
    const unit = m.unit ? ` ${stripBidi(m.unit)}` : "";
    return el("tr", {}, el("td", {text: stripBidi(m.name)}), el("td", {text: m.before ? `${m.before}${unit}` : "—"}),
      el("td", {text: m.after ? `${m.after}${unit}` : "—"}), el("td", {text: m.limit ? `${m.limit}${unit}` : "—"}));
  });
  return el("section", {className: "detail-subsection"}, el("h4", {text: "Measures"}),
    el("div", {className: "rich-table-wrap"}, el("table", {className: "rich-table"}, head, el("tbody", {}, ...rows))));
}

/** Render submission measures, checks and playtest bundle (row 155) without leaking raw IDs/digests. */
export function renderSubmissionResults(submission, {onInspectFile = null} = {}) {
  if (!submission) return null;
  const pt = submission.playtest;
  const playtest = pt ? el("section", {className: "detail-subsection"}, el("h4", {text: "Playtest bundle"}),
    facts([["Scenario", pt.scenario], ["Build", pt.build], ["Version", pt.version], ["Platform", pt.platform]]),
    pt.files?.length ? el("ul", {className: "playtest-files"}, ...pt.files.map(f => el("li", {className: "playtest-file"},
      el("span", {text: stripBidi(f.name)}), f.role ? el("span", {className: "micro quiet", text: stripBidi(f.role)}) : null,
      onInspectFile && f.availability === "available" ? button("Inspect", () => onInspectFile(f), {className: "link"}) : null))) : null) : null;
  const checks = submission.checks?.length ? el("section", {className: "detail-subsection"}, el("h4", {text: "Checks"}),
    el("ul", {className: "check-list"}, ...submission.checks.map(c => el("li", {className: "check-row"},
      el("span", {className: "check-name", text: stripBidi(c.name)}),
      el("span", {className: `micro ${c.result === "passed" || c.result === "pass" ? "accept" : "change"}`, text: stripBidi(c.result)}),
      c.detail ? el("span", {className: "small quiet", text: stripBidi(c.detail)}) : null)))) : null;
  const parts = [measuresSection(submission.measures), playtest, checks].filter(Boolean);
  return parts.length ? el("div", {className: "submission-results"}, ...parts) : null;
}
