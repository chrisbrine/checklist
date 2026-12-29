/* Pure Markdown, link, table, chart and stored rich-block parser (docs/server/shared-tickets-design.md).
 * Produces a closed tree only; never emits raw HTML and enforces exact limits matching Swift DetailRichContent/DetailMarkdown. */

const encoder = new TextEncoder();
const strictUtf8 = new TextDecoder("utf-8", {fatal: true});
const bidiAndNull = /[\p{Bidi_Control}\0]/gu;
const unsafeUrlChars = /[\x00-\x1f\x7f\s\p{Bidi_Control}]/u;
const trailingPunct = new Set([".", ",", ";", ":", "!", "?"]);
const delimiters = new Set(["<", ">", "\"", "'", "`"]);
const chartKinds = new Set(["bar", "line", "scatter"]);
const shaShape = /^[0-9a-f]{64}$/;
const maxRichBlocks = 32, maxTableCols = 20, maxTableRows = 200, maxChartSeries = 20, maxChartPoints = 1_000, maxUrlBytes = 2_048;

export const utf8Bytes = text => encoder.encode(String(text ?? "")).byteLength;
export const stripBidi = text => String(text ?? "").replace(bidiAndNull, "");

/** Decode UTF-8 bytes up to `limit`, stepping back past any split multi-byte sequence so valid UTF-8 never fails. */
export function decodeUtf8Preview(bytes, limit = 128 * 1024) {
  if (bytes.byteLength <= limit) return {text: strictUtf8.decode(bytes), truncated: false};
  let end = limit;
  while (end > 0 && (bytes[end] & 0xc0) === 0x80) end -= 1;
  return {text: strictUtf8.decode(bytes.subarray(0, end)), truncated: true};
}

/** Validate an `https://` address with no userinfo, control chars, bidi marks or excess length. */
export function isSafeHttpsUrl(raw) {
  if (typeof raw !== "string" || !raw || utf8Bytes(raw) > maxUrlBytes || unsafeUrlChars.test(raw) || !/^https:\/\//i.test(raw)) return false;
  const rest = raw.slice(8), authority = rest.split(/[/?#]/, 1)[0];
  if (!authority || authority.includes("@")) return false;
  try {
    const parsed = new URL(`https://${rest}`);
    return parsed.protocol === "https:" && Boolean(parsed.hostname) && !parsed.username && !parsed.password;
  } catch { return false; }
}

const isBoundaryBefore = (text, index) => index <= 0 || !/[\p{L}\p{N}+\-.]/u.test(text[index - 1]);

function isUnmatchedCloser(char, text) {
  const opener = {")": "(", "]": "[", "}": "{"}[char];
  if (!opener) return false;
  let balance = 0;
  for (const ch of text) balance += ch === opener ? 1 : ch === char ? -1 : 0;
  return balance < 0;
}

function trimCandidate(raw) {
  let text = raw;
  while (text.length && (trailingPunct.has(text.at(-1)) || isUnmatchedCloser(text.at(-1), text))) text = text.slice(0, -1);
  return text;
}

function extractUrlAt(text, start) {
  let end = start;
  while (end < text.length && !/\s|[\x00-\x1f\x7f]/.test(text[end]) && !delimiters.has(text[end])) end += 1;
  return trimCandidate(text.slice(start, end));
}

/** Ordered, deduplicated verified HTTPS links matching Swift `TicketsLinkScanner` and `Tests/Shared/links.json`. */
export function scanLinks(text) {
  const input = String(text ?? ""), lower = input.toLowerCase(), found = [], seen = new Set();
  for (let pos = 0; pos < input.length;) {
    const at = lower.indexOf("https://", pos);
    if (at < 0) break;
    if (!isBoundaryBefore(input, at)) { pos = at + 8; continue; }
    const raw = extractUrlAt(input, at);
    if (isSafeHttpsUrl(raw)) {
      const normalized = `https${raw.slice(5)}`;
      if (!seen.has(normalized)) { seen.add(normalized); found.push(normalized); }
    }
    pos = at + Math.max(1, raw.length);
  }
  return found;
}

function openFence(trimmed) {
  const first = trimmed[0];
  if (first !== "`" && first !== "~") return null;
  let count = 0;
  while (trimmed[count] === first) count += 1;
  return count >= 3 ? {mark: first.repeat(count), language: trimmed.slice(count).trim()} : null;
}

const isCloseFence = (trimmed, mark) => trimmed.length >= mark.length && [...trimmed].every(ch => ch === mark[0]);

function specialMarkdownLine(trimmed) {
  const heading = /^(#{1,6}) (.+)$/.exec(trimmed);
  if (heading) return {type: "heading", level: heading[1].length, text: heading[2]};
  if (trimmed.startsWith("> ")) return {type: "quote", text: trimmed.slice(2)};
  if (/^[-*+] /.test(trimmed)) return {type: "list", ordered: false, text: `• ${trimmed.slice(2)}`};
  return /^\d+\. /.test(trimmed) ? {type: "list", ordered: true, text: trimmed} : null;
}

/** Exact Swift `DetailMarkdownBlock.parse` parity parser (headings, quotes, lists, fenced code, paragraphs). */
export function parseMarkdownBlocks(text) {
  const blocks = [];
  let lines = [], fence = null;
  const flush = () => { if (lines.length) { blocks.push({type: "paragraph", text: lines.join("\n")}); lines = []; } };
  const endCode = () => { blocks.push({type: "code", language: fence.language, source: lines.join("\n")}); lines = []; fence = null; };
  for (const line of String(text ?? "").replace(/\r\n/g, "\n").split("\n")) {
    const trimmed = line.trim();
    if (fence) { if (isCloseFence(trimmed, fence.mark)) endCode(); else lines.push(line); continue; }
    const opening = openFence(trimmed);
    if (opening) { flush(); fence = opening; continue; }
    const special = specialMarkdownLine(trimmed);
    if (special) { flush(); blocks.push(special); continue; }
    if (!trimmed) flush(); else lines.push(line);
  }
  if (fence) endCode(); else flush();
  return blocks;
}

const splitPipeRow = line => line.trim().replace(/^\|/, "").replace(/\|$/, "").split("|").map(cell => cell.trim());

function isTableSeparator(line, cols) {
  if (!line || !line.includes("|") || !line.includes("-")) return false;
  const cells = splitPipeRow(line);
  return cells.length === cols && cells.every(cell => /^:?-{3,}:?$/.test(cell));
}

function tryReadGfmTable(lines, start) {
  const head = lines[start]?.trim() ?? "";
  if (!head.includes("|")) return null;
  const headers = splitPipeRow(head);
  if (headers.length < 1 || headers.length > maxTableCols || !isTableSeparator(lines[start + 1], headers.length)) return null;
  const rows = [];
  let index = start + 2;
  while (index < lines.length && rows.length < maxTableRows) {
    const line = lines[index].trim();
    if (!line || !line.includes("|")) break;
    const cells = splitPipeRow(line);
    if (cells.length !== headers.length) break;
    rows.push(cells);
    index += 1;
  }
  return {block: {type: "table", headers, rows, caption: null}, nextIndex: index};
}

const inlinePattern = /(`[^`\n]+`|\*\*[^*\n]+\*\*|~~[^~\n]+~~|\*[^*\n]+\*|\[([^\]\n]+)\]\(|(https?:\/\/[^\s<>'"`]+))/gi;

function inlineLinkToken(raw, label, urlRaw) {
  const url = label ? urlRaw : trimCandidate(urlRaw);
  return isSafeHttpsUrl(url)
    ? {kind: "link", label: stripBidi(label ?? url), url: `https${url.slice(5)}`, trail: label ? "" : raw.slice(url.length)}
    : {kind: "text", text: stripBidi(raw)};
}

function scanBalancedMarkdownUrl(input, start) {
  let depth = 0, pos = start;
  while (pos < input.length) {
    const ch = input[pos];
    if (/\s|\n/.test(ch)) return null;
    if (ch === "(") depth += 1;
    else if (ch === ")") {
      if (depth === 0) return pos > start ? {url: input.slice(start, pos), end: pos + 1} : null;
      depth -= 1;
    }
    pos += 1;
  }
  return null;
}

function inlineToken(match, input) {
  const raw = match[0];
  if (raw.startsWith("`")) return {token: {kind: "code", text: stripBidi(raw.slice(1, -1))}, nextIndex: match.index + raw.length};
  if (raw.startsWith("**")) return {token: {kind: "bold", text: stripBidi(raw.slice(2, -2))}, nextIndex: match.index + raw.length};
  if (raw.startsWith("~~")) return {token: {kind: "strike", text: stripBidi(raw.slice(2, -2))}, nextIndex: match.index + raw.length};
  if (raw.startsWith("*")) return {token: {kind: "italic", text: stripBidi(raw.slice(1, -1))}, nextIndex: match.index + raw.length};
  if (raw.startsWith("[")) {
    const found = scanBalancedMarkdownUrl(input, match.index + raw.length);
    if (!found) return {token: {kind: "text", text: stripBidi(raw)}, nextIndex: match.index + raw.length};
    const full = input.slice(match.index, found.end);
    return {token: inlineLinkToken(full, match[2], found.url), nextIndex: found.end};
  }
  if (!isBoundaryBefore(input, match.index)) return {token: {kind: "text", text: stripBidi(raw)}, nextIndex: match.index + raw.length};
  return {token: inlineLinkToken(raw, null, raw), nextIndex: match.index + raw.length};
}

/** Inline markdown tokens matching `DetailInline`: `<` and `![` disable inline parsing and stay plain text. */
export function parseInline(text) {
  const input = String(text ?? "");
  if (!input) return [];
  if (input.includes("<") || input.includes("![")) return [{kind: "text", text: stripBidi(input)}];
  const runs = [];
  let last = 0;
  inlinePattern.lastIndex = 0;
  for (let match = inlinePattern.exec(input); match; match = inlinePattern.exec(input)) {
    if (match.index > last) runs.push({kind: "text", text: stripBidi(input.slice(last, match.index))});
    const {token, nextIndex} = inlineToken(match, input);
    runs.push(token);
    if (token.trail) runs.push({kind: "text", text: stripBidi(token.trail)});
    last = nextIndex;
    inlinePattern.lastIndex = nextIndex;
  }
  if (last < input.length) runs.push({kind: "text", text: stripBidi(input.slice(last))});
  return runs;
}

const isStringRow = (row, cols) => Array.isArray(row) && row.length === cols && row.every(cell => typeof cell === "string");

/** Validate a stored `table` block (1..20 columns, 0..200 string rows), matching Swift `DetailTableData`. */
export function parseTableBlock(value) {
  const cols = value?.columns, rawRows = value?.rows;
  if (!Array.isArray(cols) || cols.length < 1 || cols.length > maxTableCols) return null;
  if (!Array.isArray(rawRows) || rawRows.length > maxTableRows) return null;
  const headers = cols.map(col => (typeof col?.label === "string" ? col.label : null));
  if (headers.includes(null) || !rawRows.every(row => isStringRow(row, cols.length))) return null;
  return {type: "table", headers, rows: rawRows, caption: typeof value.caption === "string" ? value.caption : null};
}

function readChartPoint(point, kind, label, id) {
  if (!point || typeof point.y !== "number" || !Number.isFinite(point.y)) return null;
  if (kind === "bar") return typeof point.x === "string" ? {id, label, xLabel: point.x, x: 0, y: point.y} : null;
  return typeof point.x === "number" && Number.isFinite(point.x) ? {id, label, xLabel: String(point.x), x: point.x, y: point.y} : null;
}

function readChartSeries(item, kind, offset) {
  if (!item || typeof item.label !== "string" || !item.label || !Array.isArray(item.points)) return null;
  const list = [];
  for (const pt of item.points) {
    const parsed = readChartPoint(pt, kind, item.label, offset + list.length);
    if (!parsed || offset + list.length >= maxChartPoints) return null;
    list.push(parsed);
  }
  return {label: item.label, points: list};
}

/** Validate a stored `chart` block (1..20 series, 1..1000 points), matching Swift `DetailChartData`. */
export function parseChartBlock(value) {
  if (!chartKinds.has(value?.chart_kind) || typeof value.x_label !== "string" || typeof value.y_label !== "string") return null;
  if (!Array.isArray(value.series) || value.series.length < 1 || value.series.length > maxChartSeries) return null;
  const series = [], points = [];
  for (const item of value.series) {
    const parsed = readChartSeries(item, value.chart_kind, points.length);
    if (!parsed) return null;
    series.push(parsed);
    points.push(...parsed.points);
  }
  if (!points.length) return null;
  const axis = (label, unit) => (typeof unit === "string" && unit ? `${label} (${unit})` : label);
  return {type: "chart", kind: value.chart_kind, series, points, x: axis(value.x_label, value.x_unit), y: axis(value.y_label, value.y_unit), caption: typeof value.caption === "string" ? value.caption : null};
}

function parseMediaRef(ref) {
  if (!ref || typeof ref.attachment_id !== "string" || !ref.attachment_id) return null;
  if (typeof ref.sha256 !== "string" || !shaShape.test(ref.sha256) || typeof ref.representation !== "string") return null;
  return {attachmentId: ref.attachment_id, sha256: ref.sha256, representation: ref.representation};
}

function bytesEqual(a, b) {
  const left = encoder.encode(a), right = encoder.encode(b);
  return left.byteLength === right.byteLength && left.every((byte, idx) => byte === right[idx]);
}

function parseEnvelopeBlock(item, ids) {
  if (!item || typeof item.block_id !== "string" || !item.block_id || utf8Bytes(item.block_id) > 64) return null;
  if (ids.has(item.block_id) || typeof item.type !== "string" || typeof item.fallback !== "string") return null;
  ids.add(item.block_id);
  return {id: item.block_id, type: item.type, fallback: item.fallback, value: item, reference: parseMediaRef(item.attachment_ref)};
}

/** Validate a stored rich-content JSON envelope against exact UTF-8 fallback bytes (Swift `DetailRichContent`). */
export function parseRichContent(rawJson, text) {
  let value = rawJson;
  if (typeof rawJson === "string") { try { value = JSON.parse(rawJson); } catch { return {blocks: [], valid: false}; } }
  if (value?.schema_version !== 1 || !Array.isArray(value.blocks) || value.blocks.length < 1 || value.blocks.length > maxRichBlocks) {
    return {blocks: [], valid: false};
  }
  const blocks = [], ids = new Set();
  for (const item of value.blocks) {
    const parsed = parseEnvelopeBlock(item, ids);
    if (!parsed) return {blocks: [], valid: false};
    blocks.push(parsed);
  }
  return bytesEqual(blocks.map(b => b.fallback).join("\n\n"), String(text ?? "")) ? {blocks, valid: true} : {blocks: [], valid: false};
}

const mapMermaidBlock = block => (block.type === "code" && block.language.toLowerCase() === "mermaid" ? {type: "diagram", source: block.source} : block);

/** Parse Markdown with GFM tables and Mermaid diagram recognition into a closed block tree. */
export function parseRichText(text, {contentJson = null} = {}) {
  const raw = String(text ?? ""), hasContent = contentJson !== null && contentJson !== undefined;
  if (hasContent) {
    const envelope = parseRichContent(contentJson, raw);
    if (envelope.valid) return {mode: "rich", blocks: envelope.blocks, raw, contentJson};
  }
  const lines = raw.replace(/\r\n/g, "\n").split("\n"), blocks = [];
  let start = 0, fence = null;
  const flush = end => {
    if (end > start) blocks.push(...parseMarkdownBlocks(lines.slice(start, end).join("\n")).map(mapMermaidBlock));
  };
  for (let i = 0; i < lines.length;) {
    const trimmed = lines[i].trim();
    if (fence) { if (isCloseFence(trimmed, fence.mark)) fence = null; i += 1; continue; }
    const opening = openFence(trimmed);
    if (opening) { fence = opening; i += 1; continue; }
    const table = tryReadGfmTable(lines, i);
    if (table) { flush(i); blocks.push(table.block); i = start = table.nextIndex; continue; }
    i += 1;
  }
  flush(lines.length);
  return {mode: "markdown", blocks, raw, contentJson, unavailable: hasContent};
}
