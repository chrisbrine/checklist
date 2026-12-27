/* Shared rich-text, links, charts, Mermaid, safe HTML and hostile XSS/bidi parity tests (CL-864 T3). */
import assert from "node:assert/strict";
import {readFileSync} from "node:fs";
import {test} from "node:test";
import {fileURLToPath} from "node:url";
import {installDom} from "./testing/fake-dom.js";

installDom();
const {parseMermaid, renderChart, renderMermaidDiagram} = await import("./rich-chart.js");
const {parseHtmlBlock, renderRichText} = await import("./rich-draw.js");
const {
  decodeUtf8Preview, isSafeHttpsUrl, parseChartBlock, parseInline, parseMarkdownBlocks,
  parseRichContent, parseRichText, parseTableBlock, scanLinks, stripBidi,
} = await import("./rich-text.js");

const sharedDir = fileURLToPath(new URL("../macos/Tests/Shared/", import.meta.url));
const richFixture = JSON.parse(readFileSync(`${sharedDir}rich-text.json`, "utf8"));
const linksFixture = JSON.parse(readFileSync(`${sharedDir}links.json`, "utf8"));

test("scanLinks matches every case in shared Tests/Shared/links.json", () => {
  assert.ok(linksFixture.cases.length >= 10);
  for (const item of linksFixture.cases) {
    assert.deepEqual(scanLinks(item.text), item.links, item.name);
  }
});

test("markdown blocks, inline link allowlist and inert markup match shared rich-text.json", () => {
  for (const item of richFixture.markdown_blocks) {
    const actual = parseMarkdownBlocks(item.text).map(b => (b.type === "code"
      ? {type: b.type, language: b.language, source: b.source}
      : {type: b.type, text: b.text}));
    assert.deepEqual(actual, item.expected, item.name);
  }
  for (const item of richFixture.inline_links) {
    assert.equal(isSafeHttpsUrl(item.url), item.allowed, item.name);
  }
  for (const item of richFixture.inert_inline) {
    const runs = parseInline(item.text);
    assert.deepEqual(runs, [{kind: "text", text: item.text}], item.name);
  }
});

test("stored rich envelopes, tables, charts and safe HTML match shared rich-text.json and hard limits", () => {
  for (const item of richFixture.rich_envelopes) {
    const parsed = parseRichContent(item.envelope, item.text);
    assert.equal(parsed.blocks.length, item.expected_block_count, item.name);
  }
  const over32 = {schema_version: 1, blocks: Array.from({length: 33}, (_, i) => ({block_id: `b${i}`, type: "markdown", fallback: `x${i}`}))};
  assert.equal(parseRichContent(over32, over32.blocks.map(b => b.fallback).join("\n\n")).valid, false);

  for (const item of richFixture.tables) {
    const parsed = parseTableBlock(item.block);
    assert.equal(Boolean(parsed), item.valid, item.name);
    if (parsed) { assert.deepEqual(parsed.headers, item.headers, item.name); assert.equal(parsed.rows.length, item.row_count, item.name); }
  }
  assert.equal(parseTableBlock({columns: Array.from({length: 21}, (_, i) => ({label: `c${i}`})), rows: []}), null);
  assert.equal(parseTableBlock({columns: [{label: "a"}], rows: Array.from({length: 201}, () => ["x"])}), null);

  for (const item of richFixture.charts) {
    const parsed = parseChartBlock(item.block);
    assert.equal(Boolean(parsed), item.valid, item.name);
    if (parsed) assert.deepEqual([parsed.kind, parsed.points.length, parsed.x, parsed.y], [item.kind, item.point_count, item.x, item.y], item.name);
  }
  const over20Series = {chart_kind: "line", x_label: "X", y_label: "Y", series: Array.from({length: 21}, (_, i) => ({label: `s${i}`, points: [{x: 1, y: i}]}))};
  assert.equal(parseChartBlock(over20Series), null);
  const over1000Pts = {chart_kind: "line", x_label: "X", y_label: "Y", series: [{label: "s", points: Array.from({length: 1001}, (_, i) => ({x: i, y: i}))}]};
  assert.equal(parseChartBlock(over1000Pts), null);

  for (const item of richFixture.html_blocks) {
    const doc = parseHtmlBlock(item.markup, item.css);
    assert.equal(Boolean(doc), item.valid, item.name);
    if (doc && item.block_kinds) assert.deepEqual(doc.blocks.map(b => b.kind), item.block_kinds, item.name);
    if (doc && item.first_run_texts) assert.deepEqual(doc.blocks.map(b => b.runs[0]?.text), item.first_run_texts, item.name);
  }
  assert.equal(parseHtmlBlock("<span>x</span>".repeat(2001), ""), null, "2,001 elements must fail");
  assert.equal(parseHtmlBlock(`<p>${"a".repeat(65_540)}</p>`, ""), null, ">65,536 bytes must fail");
});

test("GFM tables, 20-series SVG charts, Mermaid diagrams and Source disclosure render safely with table toggles", () => {
  const md = "| Metric | Value |\n| --- | --- |\n| First page | 2.9 ms |\n\n```mermaid\nflowchart LR\n  A[Draft] --> B[Ready]\n```";
  const parsed = parseRichText(md);
  assert.deepEqual(parsed.blocks.map(b => b.type), ["table", "diagram"]);

  const twenty = parseChartBlock({
    chart_kind: "line", caption: "20 series", x_label: "Run", y_label: "ms",
    series: Array.from({length: 20}, (_, i) => ({label: `S${i + 1}`, points: [{x: 1, y: i + 1}, {x: 2, y: i + 2}]})),
  });
  const chartNode = renderChart(twenty);
  assert.equal(chartNode.querySelectorAll("POLYLINE").length, 20);
  const toggleBtn = chartNode.querySelector("BUTTON");
  toggleBtn.listeners.get("click")[0]();
  assert.equal(chartNode.querySelectorAll("TABLE").length, 1, "one-press toggle switches SVG chart to accessible table");

  const flowNode = renderMermaidDiagram("flowchart TD\n  A[Start] -->|ok| B[Done]");
  assert.equal(flowNode.querySelectorAll("RECT").length, 2);
  flowNode.querySelector("BUTTON").listeners.get("click")[0]();
  assert.equal(flowNode.querySelectorAll("TABLE").length, 1);

  const xyNode = renderMermaidDiagram("xychart-beta\n  title \"Latency\"\n  x-axis [a, b]\n  y-axis \"ms\"\n  bar [4, 9]");
  assert.equal(xyNode.querySelectorAll("RECT").length, 2);
});

test("hostile markdown/HTML/XSS/bidi/handles enforcement and failing-rule mutation proofs", () => {
  const hostile = "<script>alert(1)</script> [click](javascript:alert(1)) https://example.com/ok\u202Eevil";
  const node = renderRichText(hostile, {showSource: true, sourceOpen: true});
  assert.equal(node.querySelectorAll("SCRIPT").length, 0);
  assert.equal(node.querySelectorAll("A").length, 0);
  assert.ok(!stripBidi(node.textContent).includes("\u202E"));

  const handles = new Map([["https://example.com/allowed", "a".repeat(32)]]);
  const opened = [];
  const desktopNode = renderRichText("Allowed https://example.com/allowed and missing https://example.com/no-handle", {
    handles, onOpenLink: handle => opened.push(handle),
  });
  const linkBtns = desktopNode.querySelectorAll("BUTTON").filter(b => b.classes.has("rich-link"));
  assert.equal(linkBtns.length, 1, "only an address with a host handle becomes a button");
  linkBtns[0].listeners.get("click")[0]();
  assert.deepEqual(opened, ["a".repeat(32)], "sends opaque handle only, never the address");

  const htmlEnv = {
    schema_version: 1,
    blocks: [{block_id: "h1", type: "html", fallback: "Plain fallback", html: "<p><strong>Bold</strong></p>", css: ""}],
  };
  const browserHtml = renderRichText("Plain fallback", {contentJson: htmlEnv, allowHtml: false});
  assert.equal(browserHtml.querySelectorAll("DIV").some(d => d.classes.has("rich-html")), false, "browser keeps HTML blocks plain");
  const desktopHtml = renderRichText("Plain fallback", {contentJson: htmlEnv, allowHtml: true});
  assert.equal(desktopHtml.querySelectorAll("DIV").some(d => d.classes.has("rich-html")), true, "desktop renders closed safe HTML subset");

  // Failing-rule mutation proof
  const brokenLinkAllow = url => url.startsWith("http");
  assert.ok(richFixture.inline_links.some(c => brokenLinkAllow(c.url) !== c.allowed), "mutation allowing http:// must fail fixture");
});

test("rendered Copy buttons and desktop handles match every case in shared Tests/Shared/links.json including balanced parens (F08)", () => {
  for (const item of linksFixture.cases) {
    const copied = [];
    const browserNode = renderRichText(item.text, {onCopyUrl: url => copied.push(url)});
    const copyBtns = browserNode.querySelectorAll("BUTTON").filter(b => b.classes.has("rich-copy-url"));
    for (const btn of copyBtns) btn.listeners.get("click")[0]();
    if (!item.text.includes("<") && !item.text.includes("![")) {
      assert.deepEqual([...new Set(copied)], item.links, `${item.name}: browser Copy URLs match shared fixture`);
      if (item.name === "markdown_link_and_balanced_parens") {
        assert.ok(copied.includes("https://en.wikipedia.org/wiki/Swift_(programming_language)"), "closing paren preserved");
      }
    }
    const handles = new Map(item.links.map((url, idx) => [url, `${idx}`.padStart(32, "a")]));
    const opened = [];
    const desktopNode = renderRichText(item.text, {handles, onOpenLink: h => opened.push(h)});
    const openBtns = desktopNode.querySelectorAll("BUTTON").filter(b => b.classes.has("rich-link"));
    for (const btn of openBtns) btn.listeners.get("click")[0]();
    if (!item.text.includes("<") && !item.text.includes("![")) {
      assert.deepEqual([...new Set(opened)], item.links.map((_, idx) => `${idx}`.padStart(32, "a")), `${item.name}: desktop handles match shared fixture`);
    }
  }
});

test("charts space 20 direct labels without collision, tolerate empty series and cap Mermaid bounds (F07)", () => {
  const twenty = parseChartBlock({
    chart_kind: "line", caption: "20 series", x_label: "Run", y_label: "ms",
    series: Array.from({length: 20}, (_, i) => ({label: `Series ${i + 1}`, points: [{x: 1, y: 10 + i * 0.05}, {x: 2, y: 10 + i * 0.05}]})),
  });
  const svg = renderChart(twenty).querySelector("SVG");
  const labelYs = svg.querySelectorAll("TEXT").filter(n => n.getAttribute("class") === "chart-direct-label").map(n => Number(n.getAttribute("y"))).sort((a, b) => a - b);
  assert.equal(labelYs.length, 20);
  for (let i = 1; i < labelYs.length; i += 1) {
    assert.ok(labelYs[i] - labelYs[i - 1] >= 18, `adjacent direct labels ${i - 1} and ${i} must stay >= 18 units apart (got ${labelYs[i] - labelYs[i - 1]})`);
  }

  const withEmpty = parseChartBlock({
    chart_kind: "line", x_label: "X", y_label: "Y",
    series: [{label: "Empty", points: []}, {label: "Populated", points: [{x: 1, y: 2}, {x: 2, y: 4}]}],
  });
  assert.ok(withEmpty, "empty + populated series passes parseChartBlock");
  const renderedEmpty = renderChart(withEmpty);
  assert.equal(renderedEmpty.querySelectorAll("POLYLINE").length, 1);

  const mermaid21 = ["xychart-beta", "  x-axis [a, b]", ...Array.from({length: 21}, (_, i) => `  line [${i}, ${i + 1}]`)].join("\n");
  assert.equal(parseMermaid(mermaid21), null, "Mermaid > 20 series refused");
  assert.equal(renderMermaidDiagram(mermaid21).querySelectorAll("SVG").length, 0);

  const vals1001 = Array.from({length: 1001}, (_, i) => String(i)).join(", ");
  assert.equal(parseMermaid(`xychart-beta\n  line [${vals1001}]`), null, "Mermaid > 1000 points refused");
  const vals1000 = Array.from({length: 1000}, (_, i) => String(i)).join(", ");
  assert.ok(parseMermaid(`xychart-beta\n  line [${vals1000}]`), "Mermaid 1000 points allowed");
});

test("decodeUtf8Preview trims before split multi-byte UTF-8 boundary without throwing (F10)", () => {
  const prefix = new Uint8Array(131_071).fill(0x61);
  const kanji = new TextEncoder().encode("文"); // 3 bytes: 0xE6 0x96 0x87
  const full = new Uint8Array(prefix.length + kanji.length);
  full.set(prefix, 0);
  full.set(kanji, prefix.length);
  const preview = decodeUtf8Preview(full, 131_072);
  assert.equal(preview.truncated, true);
  assert.equal(preview.text.length, 131_071);
  assert.equal(preview.text.endsWith("aaa"), true);
  assert.throws(() => decodeUtf8Preview(new Uint8Array([0x61, 0xff, 0x62]), 131_072), "real invalid UTF-8 still fails");
});

test("scanner and inline link renderer share exact isBoundaryBefore rule for Unicode, +, - and . (F08)", () => {
  for (const prefix of ["é", "+", "-", ".", "foo"]) {
    const sample = `${prefix}https://example.com/foo`;
    assert.deepEqual(scanLinks(sample), [], `scanner rejects ${prefix} prefix`);
    const copied = [];
    const browserNode = renderRichText(sample, {onCopyUrl: u => copied.push(u)});
    const copyBtns = browserNode.querySelectorAll("BUTTON").filter(b => b.classes.has("rich-copy-url"));
    assert.equal(copyBtns.length, 0, `renderer offers no Copy for ${prefix} prefix`);
    const handles = new Map([["https://example.com/foo", "a".repeat(32)]]);
    const desktopNode = renderRichText(sample, {handles, onOpenLink: () => copied.push("open")});
    assert.equal(desktopNode.querySelectorAll("BUTTON").filter(b => b.classes.has("rich-link")).length, 0, `no handle button for ${prefix} prefix`);
  }
});
