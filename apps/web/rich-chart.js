/* Safe text-only SVG chart and Mermaid diagram renderer with one-press table view (docs/server/shared-tickets-design.md).
 * Uses only the four design-token inks with five stroke/pattern variants (20 distinct series). Never emits raw HTML or foreignObject. */
import {button, el} from "./dom.js";
import {stripBidi} from "./rich-text.js";

const svgNs = "http://www.w3.org/2000/svg";
const inks = ["var(--accent)", "var(--change)", "var(--look)", "var(--ink-2)"];
const dashes = ["", "6 3", "2 2", "8 3 2 3", "10 2 2 2 2 2"];
const markers = ["circle", "square", "diamond", "triangle", "ring"];
const maxDiagramNodes = 40, maxDiagramEdges = 80, maxChartSeries = 20, maxChartPoints = 1_000, minLabelGap = 18;

function svgEl(tag, attrs = {}, text = null) {
  const node = document.createElementNS(svgNs, tag);
  for (const [key, value] of Object.entries(attrs)) {
    if (value !== null && value !== undefined && value !== false) node.setAttribute(key, String(value));
  }
  if (text !== null && text !== undefined) node.textContent = stripBidi(text);
  return node;
}

const styleFor = index => ({
  ink: inks[index % inks.length],
  dash: dashes[Math.floor(index / inks.length) % dashes.length],
  marker: markers[Math.floor(index / inks.length) % markers.length],
});

function extent(values) {
  const min = Math.min(...values), max = Math.max(...values);
  return min === max ? [min - 1, max + 1] : [min, max];
}

function drawPointMark(x, y, style) {
  const fill = style.marker === "ring" ? "var(--sheet)" : style.ink, stroke = style.ink;
  if (style.marker === "square") return svgEl("rect", {x: x - 3.5, y: y - 3.5, width: 7, height: 7, fill, stroke, "stroke-width": 1.5});
  if (style.marker === "diamond") return svgEl("polygon", {points: `${x},${y - 4.5} ${x + 4.5},${y} ${x},${y + 4.5} ${x - 4.5},${y}`, fill, stroke, "stroke-width": 1.5});
  if (style.marker === "triangle") return svgEl("polygon", {points: `${x},${y - 4.5} ${x + 4.5},${y + 3.5} ${x - 4.5},${y + 3.5}`, fill, stroke, "stroke-width": 1.5});
  return svgEl("circle", {cx: x, cy: y, r: 3.5, fill, stroke, "stroke-width": 1.5});
}

function axisFrame(svg, chart, box) {
  svg.append(
    svgEl("line", {x1: box.left, y1: box.bottom, x2: box.right, y2: box.bottom, stroke: "var(--edge)", "stroke-width": 1}),
    svgEl("line", {x1: box.left, y1: box.top, x2: box.left, y2: box.bottom, stroke: "var(--edge)", "stroke-width": 1}),
    svgEl("text", {x: (box.left + box.right) / 2, y: box.height - 6, "text-anchor": "middle", class: "chart-axis"}, chart.x),
    svgEl("text", {x: 12, y: (box.top + box.bottom) / 2, "text-anchor": "middle", class: "chart-axis",
      transform: `rotate(-90 12 ${(box.top + box.bottom) / 2})`}, chart.y),
  );
}

function placeDirectLabels(entries, top, bottom) {
  const placed = entries.map(item => ({...item, labelY: item.y})).sort((a, b) => a.labelY - b.labelY);
  const low = top + 10, high = bottom - 2;
  for (let i = 0; i < placed.length; i += 1) {
    placed[i].labelY = Math.max(i === 0 ? low : placed[i - 1].labelY + minLabelGap, placed[i].labelY);
  }
  const over = placed.length ? placed.at(-1).labelY - high : 0;
  if (over > 0) {
    for (let i = placed.length - 1; i >= 0; i -= 1) {
      const cap = i === placed.length - 1 ? high : placed[i + 1].labelY - minLabelGap;
      placed[i].labelY = Math.max(low, Math.min(cap, placed[i].labelY));
    }
  }
  return placed;
}

function drawNumericSeries(svg, chart, box) {
  const [minX, maxX] = extent(chart.points.map(p => p.x));
  const [minY, maxY] = extent(chart.points.map(p => p.y));
  const mapX = v => box.left + ((v - minX) / (maxX - minX)) * (box.right - box.left);
  const mapY = v => box.bottom - ((v - minY) / (maxY - minY)) * (box.bottom - box.top);
  svg.append(
    svgEl("text", {x: box.left - 6, y: box.top + 4, "text-anchor": "end", class: "chart-tick"}, maxY.toFixed(1)),
    svgEl("text", {x: box.left - 6, y: box.bottom, "text-anchor": "end", class: "chart-tick"}, minY.toFixed(1)),
  );
  const labels = [];
  chart.series.forEach((series, idx) => {
    if (!series.points.length) return;
    const style = styleFor(idx), coords = series.points.map(pt => [mapX(pt.x), mapY(pt.y)]);
    if (chart.kind === "line" && coords.length > 1) {
      svg.append(svgEl("polyline", {
        points: coords.map(([x, y]) => `${x.toFixed(1)},${y.toFixed(1)}`).join(" "),
        fill: "none", stroke: style.ink, "stroke-width": 2, ...(style.dash ? {"stroke-dasharray": style.dash} : {}),
      }));
    }
    for (const [x, y] of coords) svg.append(drawPointMark(x, y, style));
    const [lastX, lastY] = coords[coords.length - 1];
    labels.push({x: lastX, y: lastY, ink: style.ink, text: series.label});
  });
  for (const item of placeDirectLabels(labels, box.top, box.bottom)) {
    const labelX = Math.min(box.right + 8, item.x + 8);
    if (Math.abs(item.labelY - item.y) > 4) {
      svg.append(svgEl("line", {x1: item.x + 4, y1: item.y, x2: labelX - 2, y2: item.labelY, stroke: "var(--edge)", "stroke-width": 0.75}));
    }
    svg.append(svgEl("text", {x: labelX, y: item.labelY + 3, fill: item.ink, class: "chart-direct-label"}, item.text));
  }
}

function drawBarSeries(svg, chart, box) {
  const cats = [...new Set(chart.points.map(pt => pt.xLabel))];
  const [minY, maxY] = extent([0, ...chart.points.map(pt => pt.y)]);
  const mapY = v => box.bottom - ((v - minY) / (maxY - minY)) * (box.bottom - box.top);
  const groupW = (box.right - box.left) / Math.max(1, cats.length);
  const barW = Math.max(6, (groupW - 10) / Math.max(1, chart.series.length)), zeroY = mapY(0);
  svg.append(
    svgEl("text", {x: box.left - 6, y: box.top + 4, "text-anchor": "end", class: "chart-tick"}, maxY.toFixed(1)),
    svgEl("text", {x: box.left - 6, y: zeroY, "text-anchor": "end", class: "chart-tick"}, "0"),
  );
  cats.forEach((cat, catIdx) => {
    const baseX = box.left + catIdx * groupW + 5;
    svg.append(svgEl("text", {x: baseX + (groupW - 10) / 2, y: box.bottom + 14, "text-anchor": "middle", class: "chart-tick"}, cat.slice(0, 14)));
    chart.series.forEach((series, sIdx) => {
      const pt = series.points.find(p => p.xLabel === cat);
      if (!pt) return;
      const style = styleFor(sIdx), y = mapY(pt.y), top = Math.min(y, zeroY), h = Math.max(2, Math.abs(zeroY - y));
      svg.append(svgEl("rect", {
        x: (baseX + sIdx * barW).toFixed(1), y: top.toFixed(1), width: Math.max(4, barW - 2).toFixed(1), height: h.toFixed(1),
        fill: style.ink, stroke: style.dash ? "var(--sheet)" : "none", "stroke-width": style.dash ? 1.5 : 0,
        ...(style.dash ? {"stroke-dasharray": style.dash} : {}),
      }));
    });
  });
}

function chartSvg(chart) {
  const nonEmpty = chart.series.filter(s => s.points.length > 0).length;
  const plotH = chart.kind === "bar" ? 158 : Math.max(158, nonEmpty * 22);
  const box = {width: 560, height: plotH + 62, left: 56, right: 446, top: 18, bottom: 18 + plotH};
  const label = `${chart.caption ? `${chart.caption}. ` : ""}${chart.kind} chart with ${chart.series.length} series and ${chart.points.length} points.`;
  const svg = svgEl("svg", {class: "rich-svg", viewBox: `0 0 ${box.width} ${box.height}`, role: "img", "aria-label": label});
  axisFrame(svg, chart, box);
  if (chart.kind === "bar") drawBarSeries(svg, chart, box);
  else drawNumericSeries(svg, chart, box);
  return svg;
}

function chartTable(chart) {
  const head = el("thead", {}, el("tr", {},
    el("th", {text: "Series", attrs: {scope: "col"}}),
    el("th", {text: stripBidi(chart.x), attrs: {scope: "col"}}),
    el("th", {text: stripBidi(chart.y), attrs: {scope: "col"}})));
  const rows = chart.points.map(pt => el("tr", {},
    el("td", {text: stripBidi(pt.label)}),
    el("td", {text: stripBidi(pt.xLabel)}),
    el("td", {text: String(pt.y)})));
  return el("div", {className: "rich-table-wrap"}, el("table", {className: "rich-table"}, head, el("tbody", {}, ...rows)));
}

/** Render a validated chart as SVG with direct labels and a one-press accessible table toggle. */
export function renderChart(chart) {
  let asTable = false;
  const host = el("div", {className: "rich-chart-body"}, chartSvg(chart));
  const toggle = button("View as table", () => {
    asTable = !asTable;
    toggle.textContent = asTable ? "View as chart" : "View as table";
    toggle.setAttribute("aria-pressed", String(asTable));
    host.replaceChildren(asTable ? chartTable(chart) : chartSvg(chart));
  }, {className: "link rich-toggle", attrs: {"aria-pressed": "false"}});
  const head = el("div", {className: "rich-chart-head"},
    chart.caption ? el("figcaption", {className: "small", text: stripBidi(chart.caption)}) : el("span", {className: "small quiet", text: `${chart.kind} chart`}),
    toggle);
  return el("figure", {className: "rich-chart"}, head, host);
}

const parseXyValues = raw => /^\[(.+)\]$/.exec(raw.trim())?.[1]?.split(",").map(p => p.trim().replace(/^"(.*)"$/, "$1")) ?? null;

function applyXyLine(state, line) {
  const title = /^title\s+"?([^"]+)"?$/i.exec(line);
  if (title) { state.caption = title[1].trim(); return; }
  const xAxis = /^x-axis\s+(\[.+\])$/i.exec(line);
  if (xAxis) { state.xVals = parseXyValues(xAxis[1]); return; }
  const yAxis = /^y-axis\s+"([^"]+)"/i.exec(line);
  if (yAxis) { state.yLabel = yAxis[1].trim(); return; }
  const data = /^(bar|line)\s+(\[.+\])$/i.exec(line);
  if (!data) return;
  const nums = (parseXyValues(data[2]) ?? []).map(Number);
  if (nums.length && nums.every(Number.isFinite)) state.series.push({kind: data[1].toLowerCase(), values: nums});
}

function parseMermaidXy(lines) {
  const state = {caption: null, xVals: null, yLabel: "Value", series: []};
  for (const raw of lines.slice(1)) {
    const line = raw.trim();
    if (line && !line.startsWith("%%")) applyXyLine(state, line);
  }
  const totalPts = state.series.reduce((sum, item) => sum + item.values.length, 0);
  if (!state.series.length || state.series.length > maxChartSeries || totalPts < 1 || totalPts > maxChartPoints) return null;
  const labels = state.xVals ?? state.series[0].values.map((_, i) => String(i + 1));
  const built = state.series.map((item, idx) => ({
    label: `Series ${idx + 1}`,
    points: item.values.map((y, i) => ({id: idx * maxChartPoints + i, label: `Series ${idx + 1}`, xLabel: labels[i] ?? String(i + 1), x: i + 1, y})),
  }));
  return {type: "chart", kind: state.series[0].kind, series: built, points: built.flatMap(s => s.points), x: "Category", y: state.yLabel, caption: state.caption};
}

function parseNodeToken(raw) {
  const match = /^([A-Za-z0-9_-]+)(?:\[\s*"?([^"\]]+)"?\s*\]|\(\s*"?([^")]+)"?\s*\))?$/.exec(raw.trim());
  return match ? {id: match[1], label: stripBidi((match[2] ?? match[3] ?? match[1]).trim())} : null;
}

function addFlowEdge(line, nodes, edges) {
  const edge = /^(.+?)\s*--(?:>\s*(?:\|([^|]+)\|)?|-\s*([^->]+?)\s*-->)\s*(.+)$/.exec(line);
  if (!edge || edges.length >= maxDiagramEdges) return;
  const from = parseNodeToken(edge[1]), to = parseNodeToken(edge[4]);
  if (!from || !to) return;
  if (!nodes.has(from.id) && nodes.size < maxDiagramNodes) nodes.set(from.id, from.label);
  if (!nodes.has(to.id) && nodes.size < maxDiagramNodes) nodes.set(to.id, to.label);
  edges.push({from: from.id, to: to.id, label: stripBidi((edge[2] ?? edge[3] ?? "").trim())});
}

function parseMermaidFlow(lines) {
  const dir = /^(?:flowchart|graph)\s+(TD|TB|LR)$/i.exec(lines[0].trim())?.[1]?.toUpperCase();
  if (!dir) return null;
  const nodes = new Map(), edges = [];
  for (const raw of lines.slice(1)) {
    const line = raw.trim();
    if (line && !line.startsWith("%%")) addFlowEdge(line, nodes, edges);
  }
  return nodes.size ? {kind: "flow", dir, nodes: [...nodes.entries()].map(([id, label]) => ({id, label})), edges} : null;
}

/** Parse a safe subset of Mermaid (`flowchart`/`graph` and `xychart-beta`) without HTML. */
export function parseMermaid(source) {
  const lines = String(source ?? "").replace(/\r\n/g, "\n").split("\n").filter(line => line.trim());
  if (!lines.length) return null;
  return /^xychart-beta$/i.test(lines[0].trim()) ? parseMermaidXy(lines) : parseMermaidFlow(lines);
}

function flowSvg(flow) {
  const horizontal = flow.dir === "LR", boxW = 136, boxH = 34, gap = 28;
  const cols = horizontal ? flow.nodes.length : 1, rows = horizontal ? 1 : flow.nodes.length;
  const width = Math.max(240, cols * boxW + (cols + 1) * gap), height = Math.max(90, rows * boxH + (rows + 1) * gap);
  const pos = new Map();
  const svg = svgEl("svg", {class: "rich-svg", viewBox: `0 0 ${width} ${height}`, role: "img", "aria-label": `Diagram with ${flow.nodes.length} nodes and ${flow.edges.length} links.`});
  flow.nodes.forEach((node, idx) => {
    const x = horizontal ? gap + idx * (boxW + gap) : (width - boxW) / 2, y = horizontal ? (height - boxH) / 2 : gap + idx * (boxH + gap);
    pos.set(node.id, {x, y, cx: x + boxW / 2, cy: y + boxH / 2});
    svg.append(
      svgEl("rect", {x, y, width: boxW, height: boxH, rx: 6, fill: "var(--sheet)", stroke: "var(--accent)", "stroke-width": 1.5}),
      svgEl("text", {x: x + boxW / 2, y: y + 21, "text-anchor": "middle", class: "chart-node-label"}, node.label.slice(0, 22)),
    );
  });
  for (const edge of flow.edges) {
    const a = pos.get(edge.from), b = pos.get(edge.to);
    if (!a || !b) continue;
    const [x1, y1] = horizontal ? [a.x + boxW, a.cy] : [a.cx, a.y + boxH], [x2, y2] = horizontal ? [b.x, b.cy] : [b.cx, b.y];
    svg.append(svgEl("line", {x1, y1, x2, y2, stroke: "var(--edge)", "stroke-width": 1.5}));
    if (edge.label) svg.append(svgEl("text", {x: (x1 + x2) / 2, y: (y1 + y2) / 2 - 4, "text-anchor": "middle", class: "chart-tick"}, edge.label.slice(0, 18)));
  }
  return svg;
}

function flowTable(flow) {
  const labels = new Map(flow.nodes.map(node => [node.id, node.label]));
  const head = el("thead", {}, el("tr", {}, el("th", {text: "From", attrs: {scope: "col"}}), el("th", {text: "To", attrs: {scope: "col"}}), el("th", {text: "Label", attrs: {scope: "col"}})));
  const rows = flow.edges.map(e => el("tr", {}, el("td", {text: labels.get(e.from) ?? e.from}), el("td", {text: labels.get(e.to) ?? e.to}), el("td", {text: e.label || "—"})));
  return el("div", {className: "rich-table-wrap"}, el("table", {className: "rich-table"}, head, el("tbody", {}, ...rows)));
}

/** Render a Mermaid block as safe SVG (chart or flow) with table toggle, or plain code when unsupported. */
export function renderMermaidDiagram(source) {
  const parsed = parseMermaid(source);
  if (!parsed) return el("div", {className: "rich-code-wrap"}, el("pre", {}, el("code", {text: stripBidi(source)})));
  if (parsed.type === "chart") return renderChart(parsed);
  let asTable = false;
  const body = el("div", {className: "rich-chart-body"}, flowSvg(parsed));
  const toggle = button("View as table", () => {
    asTable = !asTable;
    toggle.textContent = asTable ? "View as diagram" : "View as table";
    toggle.setAttribute("aria-pressed", String(asTable));
    body.replaceChildren(asTable ? flowTable(parsed) : flowSvg(parsed));
  }, {className: "link rich-toggle", attrs: {"aria-pressed": "false"}});
  return el("figure", {className: "rich-chart"}, el("div", {className: "rich-chart-head"}, el("span", {className: "small quiet", text: "Diagram"}), toggle), body);
}
