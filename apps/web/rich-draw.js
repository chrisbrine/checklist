/* Text-only DOM renderer for parsed rich text, closed HTML subset (desktop only) and Source disclosure (CL-864 T3).
 * Never uses innerHTML or untrusted styles. Browser keeps HTML blocks plain and URLs as text with Copy. */
import {button, disclosure, el, note} from "./dom.js";
import {renderChart, renderMermaidDiagram} from "./rich-chart.js";
import {isSafeHttpsUrl, parseChartBlock, parseInline, parseRichText, parseTableBlock, stripBidi, utf8Bytes} from "./rich-text.js";

const maxHtmlBytes = 65_536, maxCssBytes = 16_384, maxHtmlNodes = 2_000, maxHtmlDepth = 32;
const allowedTags = new Set(["section", "div", "span", "p", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "li", "blockquote",
  "pre", "code", "strong", "em", "b", "i", "u", "s", "br", "hr", "figure", "figcaption", "table", "caption", "thead", "tbody", "tfoot", "tr", "th", "td", "a"]);
const commonAttrs = new Set(["class", "lang", "dir", "aria-label"]);
const inactiveCss = new Set(["background-color", "font-size", "line-height", "white-space", "overflow-wrap", "border", "border-color",
  "border-style", "border-width", "padding", "margin", "width", "max-width", "display", "gap", "flex-direction", "flex-wrap",
  "align-items", "justify-content", "grid-template-columns", "padding-top", "padding-right", "padding-bottom", "padding-left",
  "margin-top", "margin-right", "margin-bottom", "margin-left"]);
const weightStyle = {"font-weight:bold": {bold: true}, "font-weight:700": {bold: true}, "font-weight:bolder": {bold: true},
  "font-weight:600": {bold: true}, "font-weight:800": {bold: true}, "font-weight:900": {bold: true}, "font-weight:normal": {bold: false},
  "font-weight:400": {bold: false}, "font-style:italic": {italic: true}, "font-style:normal": {italic: false},
  "text-decoration:line-through": {strike: true}, "text-decoration:none": {strike: false}};
const alignMap = {left: "leading", start: "leading", justify: "leading", center: "center", right: "trailing", end: "trailing"};
const namedEntities = {amp: "&", lt: "<", gt: ">", quot: "\"", apos: "'", nbsp: "\u00a0"};
const blockKindMap = {h1: "heading", h2: "heading", h3: "heading", h4: "heading", h5: "heading", h6: "heading",
  li: "bullet", blockquote: "quote", pre: "code", hr: "rule", section: "text", div: "text", p: "text", figure: "text", figcaption: "text", caption: "text", tr: "text"};
const tagStyleFlags = {strong: {bold: true}, b: {bold: true}, th: {bold: true}, em: {italic: true}, i: {italic: true}, blockquote: {italic: true}, code: {code: true}, pre: {code: true}, s: {strike: true}};
const baseStyle = () => ({bold: false, italic: false, code: false, strike: false, color: null, alignment: "leading", link: null});
const textNode = text => (typeof document.createTextNode === "function" ? document.createTextNode(text) : el("span", {text}));

function parseHexColor(value) {
  if (!/^#([0-9a-f]{3}|[0-9a-f]{4}|[0-9a-f]{6}|[0-9a-f]{8})$/i.test(value)) return null;
  const raw = value.slice(1);
  return `#${(raw.length <= 4 ? [...raw].map(c => c + c).join("") : raw).toLowerCase()}`;
}

function parseCssDecl(entry) {
  const [key, rawVal, extra] = entry.split(":");
  if (extra !== undefined || rawVal === undefined) return null;
  const k = key.trim(), v = rawVal.trim().toLowerCase();
  if (k === "color") return v === "currentcolor" ? {color: null} : parseHexColor(v) ? {color: parseHexColor(v)} : null;
  if (k === "text-align") return Object.hasOwn(alignMap, v) ? {alignment: alignMap[v]} : null;
  if (Object.hasOwn(weightStyle, `${k}:${v}`)) return weightStyle[`${k}:${v}`];
  return inactiveCss.has(k) && v && !/url\(|@|var\(/.test(v) ? {} : null;
}

function parseSelectorStep(raw) {
  const parts = raw.split(".");
  if (parts.length > 2 || parts.some(p => !/^[A-Za-z0-9_-]*$/.test(p)) || !parts.at(-1)) return null;
  return {tag: parts[0].toLowerCase(), classes: parts.slice(1)};
}

function parseCssRuleChunk(chunk) {
  const [selPart, declPart, extra] = chunk.split("{");
  if (extra !== undefined || declPart === undefined) return null;
  const selectors = selPart.split(",").map(sel => sel.trim().split(/\s+/).filter(Boolean).map(parseSelectorStep));
  if (!selectors.length || selectors.some(s => s.length < 1 || s.length > 4 || s.includes(null))) return null;
  const decls = declPart.split(";").map(d => d.trim()).filter(Boolean).map(parseCssDecl);
  return decls.length && !decls.includes(null) ? {selectors, decls} : null;
}

function parseCssRules(css) {
  const src = String(css ?? "").trim();
  if (!src) return [];
  const pieces = src.endsWith("}") ? src.split("}") : [];
  if (utf8Bytes(src) > maxCssBytes || pieces.length < 2 || pieces.length > 129) return null;
  const rules = pieces.slice(0, -1).map(parseCssRuleChunk);
  return rules.includes(null) ? null : rules;
}

const stepMatches = (step, info) => (!step.tag || step.tag === info.tag) && step.classes.every(c => info.classes.includes(c));

function selectorMatches(steps, info, ancestors) {
  if (!stepMatches(steps.at(-1), info)) return false;
  let need = steps.length - 2;
  for (let i = ancestors.length - 1; i >= 0 && need >= 0; i -= 1) if (stepMatches(steps[need], ancestors[i])) need -= 1;
  return need < 0;
}

function decodeEntityToken(body) {
  if (body[0] === "#") {
    const code = body[1]?.toLowerCase() === "x" ? Number.parseInt(body.slice(2), 16) : Number.parseInt(body.slice(1), 10);
    return Number.isInteger(code) && code > 0 && code <= 0x10ffff ? String.fromCodePoint(code) : null;
  }
  return Object.hasOwn(namedEntities, body.toLowerCase()) ? namedEntities[body.toLowerCase()] : null;
}

function decodeEntities(raw) {
  let ok = true;
  const out = raw.replace(/&(#x[0-9a-f]+|#[0-9]+|[a-z]+);/gi, (_, body) => {
    const val = decodeEntityToken(body);
    if (val === null) ok = false;
    return val ?? "";
  });
  return ok && !/&[^;\s]*;/.test(raw.replace(/&(#x[0-9a-f]+|#[0-9]+|[a-z]+);/gi, "")) ? out : null;
}

const isAttrAllowed = (tag, name) => commonAttrs.has(name) || (name === "href" && tag === "a") || ((tag === "th" || tag === "td") && (name === "rowspan" || name === "colspan"));

function parseAttrs(raw, tag) {
  const attrs = {}, rx = /([A-Za-z][A-Za-z0-9_-]*)\s*=\s*(?:"([^"]*)"|'([^']*)')/g;
  let cursor = 0;
  for (let m = rx.exec(raw); m; m = rx.exec(raw)) {
    if (raw.slice(cursor, m.index).trim() || !isAttrAllowed(tag, m[1]) || Object.hasOwn(attrs, m[1])) return null;
    const val = decodeEntities(m[2] ?? m[3] ?? "");
    if (val === null) return null;
    attrs[m[1]] = val;
    cursor = m.index + m[0].length;
  }
  return raw.slice(cursor).trim() ? null : attrs;
}

function computeStyle(tag, attrs, frames, rules) {
  const style = {...(frames.at(-1)?.style ?? baseStyle()), ...(tagStyleFlags[tag] ?? {})};
  if (tag === "a") style.link = isSafeHttpsUrl(attrs.href) ? `https${attrs.href.slice(5)}` : null;
  const elInfo = {tag, classes: (attrs.class ?? "").split(/\s+/).filter(Boolean)};
  const ancestors = frames.map(f => f.elInfo);
  for (const rule of rules) if (rule.selectors.some(s => selectorMatches(s, elInfo, ancestors))) Object.assign(style, ...rule.decls);
  return {elInfo, style};
}

function listMarkerFor(frames) {
  for (let i = frames.length - 1; i >= 0; i -= 1) {
    if (frames[i].elInfo.tag === "ol") { frames[i].listItem += 1; return `${frames[i].listItem}. `; }
    if (frames[i].elInfo.tag === "ul") return "• ";
  }
  return "• ";
}

function addHtmlText(state, text, style) {
  const plain = state.block.kind === "code" ? text : text.replace(/\s+/g, " ");
  state.block.runs.push({text: stripBidi(plain), style});
}

function flushHtmlBlock(state) {
  if (state.block.kind === "rule" || state.block.runs.some(r => r.text.trim())) state.blocks.push(state.block);
  state.block = {kind: "text", runs: []};
}

function applyHtmlTag(state, tag, style) {
  if (Object.hasOwn(blockKindMap, tag)) {
    flushHtmlBlock(state);
    state.block = {kind: blockKindMap[tag], runs: []};
    if (state.block.kind === "bullet") addHtmlText(state, listMarkerFor(state.frames), style);
  } else if (tag === "br") state.block.runs.push({text: "\n", style});
  else if ((tag === "td" || tag === "th") && state.block.runs.length) addHtmlText(state, "  ·  ", style);
}

function openHtmlTag(state, rawTag, rules) {
  const selfClose = rawTag.endsWith("/"), parts = /^([A-Za-z][A-Za-z0-9]*)([\s\S]*)$/.exec(selfClose ? rawTag.slice(0, -1).trim() : rawTag);
  const tag = parts?.[1].toLowerCase();
  state.nodeCount += 1;
  if (!tag || state.nodeCount > maxHtmlNodes || state.frames.length >= maxHtmlDepth || !allowedTags.has(tag)) return false;
  const attrs = parseAttrs(parts[2], tag);
  if (!attrs) return false;
  const {elInfo, style} = computeStyle(tag, attrs, state.frames, rules);
  applyHtmlTag(state, tag, style);
  if (!selfClose) state.frames.push({elInfo, style, listItem: 0});
  else if (Object.hasOwn(blockKindMap, tag)) flushHtmlBlock(state);
  return true;
}

function stepHtmlTag(state, rawTag, rules) {
  if (!rawTag.startsWith("/")) return openHtmlTag(state, rawTag, rules);
  const closeName = rawTag.slice(1).trim().toLowerCase();
  if (state.frames.at(-1)?.elInfo.tag !== closeName) return false;
  state.frames.pop();
  if (Object.hasOwn(blockKindMap, closeName)) flushHtmlBlock(state);
  return true;
}

function feedHtmlText(state, text) {
  const chunk = decodeEntities(text);
  if (chunk === null) return false;
  addHtmlText(state, chunk, state.frames.at(-1)?.style ?? baseStyle());
  return true;
}

function scanHtmlLoop(normalized, state, rules) {
  for (let pos = 0; pos < normalized.length;) {
    const lt = normalized.indexOf("<", pos);
    if (lt !== pos && !feedHtmlText(state, normalized.slice(pos, lt < 0 ? normalized.length : lt))) return false;
    if (lt < 0) break;
    const gt = normalized.indexOf(">", lt);
    if (gt < 0 || !stepHtmlTag(state, normalized.slice(lt + 1, gt).trim(), rules)) return false;
    pos = gt + 1;
  }
  return !state.frames.length;
}

/** Parse the closed safe HTML/CSS subset matching Swift `DetailHTMLDocument` + `DetailCSSRule`. Returns null on any violation. */
export function parseHtmlBlock(markup, css = "") {
  if (typeof markup !== "string" || utf8Bytes(markup) > maxHtmlBytes || markup.includes("<!") || markup.includes("<?")) return null;
  const rules = parseCssRules(css);
  if (!rules) return null;
  const state = {frames: [], blocks: [], nodeCount: 1, block: {kind: "text", runs: []}};
  if (!scanHtmlLoop(markup.replace(/<(br|hr)\s*>/gi, "<$1/>"), state, rules)) return null;
  flushHtmlBlock(state);
  return state.blocks.length ? {blocks: state.blocks} : null;
}

function renderLinkToken(token, ctx) {
  const handle = ctx.handles?.get?.(token.url) ?? null;
  if (handle && typeof ctx.onOpenLink === "function") return button(token.label, () => ctx.onOpenLink(handle), {className: "link rich-link", data: {handle}});
  const shown = token.label === token.url ? token.url : `${token.label}: ${token.url}`;
  if (ctx.handles) return el("span", {className: "rich-url", text: shown});
  return el("span", {className: "rich-url-copy"}, el("span", {className: "rich-url", text: shown}),
    button("Copy", () => ctx.onCopyUrl?.(token.url), {className: "link rich-copy-url", attrs: {"aria-label": `Copy link ${token.url}`}}));
}

function renderRuns(text, ctx) {
  const tagMap = {bold: "strong", italic: "em", strike: "del"};
  return parseInline(text).map(token => {
    if (tagMap[token.kind]) return el(tagMap[token.kind], {text: token.text});
    if (token.kind === "code") return el("code", {className: "rich-inline-code", text: token.text});
    if (token.kind === "link") return renderLinkToken(token, ctx);
    return textNode(token.text);
  });
}

function renderTable(table) {
  const head = el("thead", {}, el("tr", {}, ...table.headers.map(h => el("th", {text: stripBidi(h), attrs: {scope: "col"}}))));
  const body = el("tbody", {}, ...table.rows.map(row => el("tr", {}, ...row.map(cell => el("td", {text: stripBidi(cell)})))));
  return el("figure", {className: "rich-table-figure"}, table.caption ? el("figcaption", {className: "small", text: stripBidi(table.caption)}) : null,
    el("div", {className: "rich-table-wrap"}, el("table", {className: "rich-table"}, head, body)));
}

function renderHtmlNode(doc, ctx) {
  const tags = {heading: "h4", quote: "blockquote", code: "pre"};
  return el("div", {className: "rich-html"}, ...doc.blocks.map(block => {
    if (block.kind === "rule") return el("hr", {className: "rich-rule"});
    const align = block.runs[0]?.style.alignment;
    const alignCls = align === "center" ? " rich-align-center" : align === "trailing" ? " rich-align-right" : "";
    const children = block.runs.map(run => {
      const cls = [run.style.bold && "rich-b", run.style.italic && "rich-i", run.style.strike && "rich-s", run.style.code && "rich-inline-code"].filter(Boolean).join(" ");
      if (run.style.link) return renderLinkToken({label: run.text, url: run.style.link}, ctx);
      return cls ? el("span", {className: cls, text: run.text}) : textNode(run.text);
    });
    return el(tags[block.kind] ?? "p", {className: `rich-html-${block.kind}${alignCls}`}, ...children);
  }));
}

function renderMarkdownBlock(block, ctx) {
  if (block.type === "heading") {
    const level = Math.min(6, Math.max(ctx.baseHeadingLevel ?? 4, (ctx.baseHeadingLevel ?? 4) + block.level - 1));
    return el(`h${level}`, {className: "rich-heading"}, ...renderRuns(block.text, ctx));
  }
  if (block.type === "quote") return el("blockquote", {className: "rich-quote"}, ...renderRuns(block.text, ctx));
  if (block.type === "list") return el("p", {className: "rich-list-item"}, ...renderRuns(block.text, ctx));
  if (block.type === "code") {
    return el("div", {className: "rich-code-wrap"}, block.language ? el("span", {className: "rich-code-lang micro quiet", text: stripBidi(block.language)}) : null,
      el("pre", {}, el("code", {text: stripBidi(block.source)})));
  }
  if (block.type === "table") return renderTable(block);
  if (block.type === "diagram") return renderMermaidDiagram(block.source);
  return el("p", {className: "rich-p"}, ...renderRuns(block.text, ctx));
}

function renderRichHtml(block, ctx, fallback, unavailable) {
  if (!ctx.allowHtml) return fallback();
  const doc = parseHtmlBlock(block.value?.html, block.value?.css ?? "");
  return doc ? renderHtmlNode(doc, ctx) : unavailable();
}

function renderRichBlock(block, ctx) {
  const fallback = () => el("div", {className: "rich-fallback"}, ...parseRichText(block.fallback).blocks.map(b => renderMarkdownBlock(b, ctx)));
  const unavailable = () => el("div", {}, note("Rich view unavailable", "small quiet"), fallback());
  if (block.type === "markdown") return fallback();
  if (block.type === "table") { const t = parseTableBlock(block.value); return t ? renderTable(t) : unavailable(); }
  if (block.type === "chart") { const c = parseChartBlock(block.value); return c ? renderChart(c) : unavailable(); }
  if (block.type === "html") return renderRichHtml(block, ctx, fallback, unavailable);
  if (block.type === "media") {
    return el("div", {className: "rich-media-block"}, fallback(),
      block.reference && ctx.onOpenMedia
        ? button("Inspect attachment", e => ctx.onOpenMedia(block.reference, e.currentTarget), {className: "link", data: {key: `rich-media:${block.reference.attachmentId}`}})
        : note("Attachment preview unavailable", "small quiet"));
  }
  return unavailable();
}

/** Source disclosure showing exact plain text and stored rich JSON with Copy. */
export function renderSourceDisclosure({raw, contentJson = null, key = "source", expanded = false, onToggle, onCopy}) {
  return disclosure({
    label: "Source", key, expanded, onToggle: (_, next) => onToggle?.(next),
    content: () => [
      el("div", {className: "rich-source-box"},
        el("div", {className: "rich-source-head"}, el("span", {className: "micro quiet", text: "Plain text"}),
          onCopy ? button("Copy", () => onCopy(raw, "source"), {className: "link", data: {key: `${key}:copy`}}) : null),
        el("pre", {className: "plain"}, el("code", {text: raw}))),
      contentJson ? el("div", {className: "rich-source-box"}, el("span", {className: "micro quiet", text: "Stored rich JSON"}),
        el("pre", {className: "plain"}, el("code", {text: typeof contentJson === "string" ? contentJson : JSON.stringify(contentJson)}))) : null,
    ],
  });
}

/** Render text or stored rich content as safe DOM nodes, with optional Source toggle. */
export function renderRichText(text, ctx = {}) {
  const parsed = parseRichText(text, {contentJson: ctx.contentJson ?? null});
  const nodes = parsed.mode === "rich"
    ? parsed.blocks.map(block => renderRichBlock(block, ctx))
    : [parsed.unavailable ? note("Rich view unavailable", "small quiet") : null, ...parsed.blocks.map(block => renderMarkdownBlock(block, ctx))];
  const wrap = el("div", {className: "rich-body"}, ...nodes);
  if (!ctx.showSource) return wrap;
  return el("div", {className: "rich-container"}, wrap, renderSourceDisclosure({
    raw: parsed.raw, contentJson: ctx.contentJson ?? null, key: ctx.sourceKey ?? "rich:source",
    expanded: Boolean(ctx.sourceOpen), onToggle: ctx.onToggleSource, onCopy: ctx.onCopySource,
  }));
}
