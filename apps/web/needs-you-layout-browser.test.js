/* Every state of the Needs You page in every room: nothing is cut, all of it can be hit and read, nothing stands twice, and no ID shows. The functions run in the
 * page, so that the check in WebKit uses the same ones. */
import assert from "node:assert/strict";
import {after, before, test} from "node:test";
import {Bench, skip} from "./needs-you-bench.test.js";
import {rarer, states} from "./needs-you-states.test.js";

const sizes = {"1,280 px": {width: 1280, height: 860}, "1,100 px": {width: 1100, height: 740}, "900 px": {width: 900, height: 650}, "375 px": {width: 375, height: 812, isPhone: true}, "320 px": {width: 320, height: 640, isPhone: true}};
/** Every width with the usual text and with the largest one. */
export const rooms = {...sizes, ...Object.fromEntries(Object.entries(sizes).map(([name, size]) => [`${name} with text at 180 percent`, {...size, scale: 1.8}])), "1,280 px at 200 percent zoom": {width: 640, height: 430}};

/** Runs in the page: parts that are cut, stand outside, or are too small to hit. A row may shorten its title, because the request has it in full. `width` is what the window
 * was asked to have: a phone makes `innerWidth` larger when a part does not fit. */
export function roomFaults(least, width) {
  const isShown = node => node.checkVisibility() && !node.closest(".visually-hidden, svg") && !(node.closest(".pane-head")?.getBoundingClientRect().width <= 1);
  const isCut = node => node.clientWidth && node.scrollWidth > node.clientWidth + 1 && getComputedStyle(node).display !== "inline" && !node.matches("input, select, textarea, .ask-meta, .ask-first");
  const isOutside = node => { const {left, right, width: own} = node.getBoundingClientRect(); return own && (left < -14 || right > width + 0.5); };
  const isSmall = node => {
    const {width: own, height} = (node.matches("[type=radio], [type=checkbox]") ? node.closest("label") : node).getBoundingClientRect();
    return node.matches("button, select, input, textarea, a") && (own < 24 || height < least);
  };
  const parts = [...document.querySelectorAll("#main *, #detail *")].filter(isShown), name = node => `${node.dataset.key ?? node.className} “${node.textContent.trim().slice(0, 30)}” of ${Math.round(node.getBoundingClientRect().width)} x ${Math.round(node.getBoundingClientRect().height)}`;
  const faults = [["cut", isCut], ["outside", isOutside], ["too small", isSmall]].flatMap(([what, test]) => parts.filter(test).map(node => `${what}: ${name(node)}`));
  const isWide = Math.max(document.scrollingElement.scrollWidth, innerWidth) > width;
  return {faults: isWide ? [...faults, `the window is ${document.scrollingElement.scrollWidth} px wide`] : faults, count: parts.length};
}

/** Runs in the page: the head, the list and the request share the window. None of them lies over another one, they reach its edges, and each control is on top where it stands. */
export function placeFaults() {
  const boxOf = selector => { const node = document.querySelector(selector), {left, right, top, bottom, width} = node.getBoundingClientRect(); return node.checkVisibility() && width > 1 ? {selector, left, right, top, bottom} : null; };
  const boxes = [".topbar", ".rail", ".list-pane > .pane-head", "#list", ".detail-pane"].map(boxOf).filter(Boolean), pairs = boxes.flatMap((one, at) => boxes.slice(at + 1).map(other => [one, other]));
  const isOver = ([one, other]) => Math.min(one.right, other.right) - Math.max(one.left, other.left) > 1 && Math.min(one.bottom, other.bottom) - Math.max(one.top, other.top) > 1;
  const faults = pairs.filter(isOver).map(([one, other]) => `${one.selector} lies over ${other.selector}`), edges = [Math.min(...boxes.map(box => box.left)), Math.min(...boxes.map(box => box.top)), document.documentElement.clientWidth - Math.max(...boxes.map(box => box.right))];
  if (edges.some(gap => gap > 24)) faults.push(`empty at the edges: ${edges.map(Math.round)}`);
  for (const node of document.querySelectorAll("#main :is(button, input, select), #detail :is(button, input, select, textarea)")) {
    if (!node.checkVisibility()) continue;
    const box = node.getBoundingClientRect(), room = (node.closest(".ask-list") ?? node.closest(".pane")).getBoundingClientRect(), [x, y] = [box.left + box.width / 2, box.top + box.height / 2];
    if (y < Math.max(room.top, 0) || y > Math.min(room.bottom, innerHeight)) continue;
    const top = document.elementFromPoint(x, y);
    if (!node.contains(top) && !top?.closest("label")?.contains(node)) faults.push(`covered: ${node.dataset.key ?? node.id}`);
  }
  return faults;
}

/** Runs in the page: the lowest contrast of a word with what is behind it, and all words below 4.5 to 1. */
export function contrasts() {
  const canvas = document.createElement("canvas").getContext("2d", {willReadFrequently: true}), linear = part => (part <= 0.04045 ? part / 12.92 : ((part + 0.055) / 1.055) ** 2.4);
  const channels = color => { canvas.clearRect(0, 0, 1, 1); canvas.fillStyle = color; canvas.fillRect(0, 0, 1, 1); return [...canvas.getImageData(0, 0, 1, 1).data]; };
  const brightness = color => channels(color).slice(0, 3).map(part => linear(part / 255)).reduce((sum, part, at) => sum + part * [0.2126, 0.7152, 0.0722][at], 0);
  const ground = node => { for (let at = node; at; at = at.parentElement) { const color = getComputedStyle(at).backgroundColor; if (channels(color)[3] > 250) return color; } return getComputedStyle(document.body).backgroundColor; };
  const seen = [];
  for (const node of document.querySelectorAll("#main *, #detail *")) {
    const words = [...node.childNodes].filter(part => part.nodeType === Node.TEXT_NODE).map(part => part.textContent.trim()).join(" ") || node.value || node.placeholder;
    if (!words || !node.checkVisibility() || node.closest(".visually-hidden")) continue;
    const isEmpty = node.placeholder && !node.value, [high, low] = [brightness(getComputedStyle(node, isEmpty ? "::placeholder" : null).color), brightness(ground(node))].sort((a, b) => b - a);
    seen.push({words: String(words).slice(0, 40), ratio: (high + 0.05) / (low + 0.05)});
  }
  return {least: Math.min(...seen.map(one => one.ratio)), weak: seen.filter(one => one.ratio < 4.5).map(({words, ratio}) => `${words} ${ratio.toFixed(2)}`), count: seen.length};
}

/** Runs in the page: texts that stand twice although the design wants them once. A title stands in its row and once more. The place of a request stands in its row
 * and in the first line of the request. The words that name the parts of each answer come again with each answer. */
export function repeats() {
  const counts = new Map(), clean = text => text.replace(/\s+/g, " ").trim(), titles = new Set([...document.querySelectorAll(".ask-title")].map(node => clean(node.textContent)));
  for (const node of document.querySelectorAll("#main *, #detail *")) {
    if (!node.checkVisibility() || node.closest(".visually-hidden, .ask-meta, .ask-first, .ask-answer-head, dt, .ask-receivers")) continue;
    const text = clean([...node.childNodes].filter(part => part.nodeType === Node.TEXT_NODE).map(part => part.textContent).join(""));
    if (text.length > 1) counts.set(text, (counts.get(text) ?? 0) + 1);
  }
  return [...counts].filter(([text, count]) => count > (titles.has(text) ? 2 : 1) && !/^(Look|Compare|\d+)$/.test(text)).map(([text, count]) => `${count} times: ${text}`);
}

/** Runs in the page: what stands too often inside longer texts: a title for the third time, and the size of a file for the second time. */
export function hiddenRepeats() {
  const isShown = node => node.checkVisibility() && !node.closest(".visually-hidden"), wordsOf = node => [...node.childNodes].filter(part => part.nodeType === Node.TEXT_NODE).map(part => part.textContent).join("");
  const texts = [...document.querySelectorAll("#main *, #detail *")].filter(isShown).map(wordsOf), titles = [...new Set([...document.querySelectorAll(".ask-title")].map(wordsOf))];
  const sizes = [...document.querySelectorAll(".ask-file, .ask-files")].filter(isShown).flatMap(node => node.innerText.match(/[\d.,]+ (bytes|[KMG]B)/g) ?? []);
  return [...titles.filter(title => texts.filter(text => text.includes(title)).length > 2).map(title => `a third time: ${title}`), ...sizes.filter((size, at) => sizes.indexOf(size) !== at).map(size => `a second time: ${size}`)];
}

/** Runs in the page: marks of the machine that a reader sees or hears. */
export function machineMarks() {
  const marks = /\b(req|att|opt|tick|man|ans|obj)-|[0-9a-f]{16}|\b(907|908|731|730|729|728|702|8841|8838)\b|p1_|undefined|null|NaN|\[object/, texts = [document.querySelector("#main").innerText, document.querySelector("#detail").innerText];
  for (const node of document.querySelectorAll("#main *, #detail *")) for (const name of ["aria-label", "title", "alt", "placeholder"]) texts.push(node.getAttribute(name) ?? "");
  return texts.flatMap(text => text.split("\n")).filter(text => marks.test(text));
}

/** Runs in the page: controls without a name, headings that skip a level, and parts that are named and not there. */
export function wrongNames() {
  const isShown = node => node.checkVisibility(), nameOf = node => node.getAttribute("aria-label") || node.labels?.[0]?.textContent || node.textContent || "";
  const nameless = [...document.querySelectorAll("#main :is(button, input, select), #detail :is(button, input, select, textarea)")].filter(node => isShown(node) && !nameOf(node).trim()).map(node => `no name: ${node.dataset.key}`);
  const levels = [1, ...[...document.querySelectorAll("#main :is(h1, h2, h3, h4), #detail :is(h1, h2, h3, h4)")].filter(isShown).map(node => Number(node.tagName[1]))];
  const lost = [...document.querySelectorAll("[aria-controls], [aria-describedby], [aria-labelledby]")].flatMap(node => ["aria-controls", "aria-describedby", "aria-labelledby"].flatMap(name => (node.getAttribute(name) ?? "").split(" ").filter(Boolean))).filter(id => !document.getElementById(id));
  return [...nameless, ...levels.filter((level, at) => at && level > levels[at - 1] + 1).map(level => `a level is missing before h${level}`), ...lost.map(id => `not there: ${id}`)];
}

/** Everything that is wrong with what the page shows now in a room. */
export async function look(tab, {isPhone, width}) {
  const room = await tab.run(roomFaults, isPhone ? 43.5 : 23.5, width), contrast = await tab.run(contrasts);
  return {faults: [...room.faults, ...await tab.run(placeFaults), ...contrast.weak.map(text => `hard to read: ${text}`), ...await tab.run(repeats), ...await tab.run(hiddenRepeats), ...(await tab.run(machineMarks)).map(text => `machine mark: ${text}`), ...await tab.run(wrongNames)], least: contrast.least, count: room.count, words: contrast.count};
}

const all = {...states, ...rarer}, lanes = 4;

if (import.meta.main) {
  let benches = [];
  before(async () => { if (!skip) benches = await Promise.all(Array.from({length: lanes}, () => Bench.start())); });
  after(() => Promise.all(benches.map(bench => bench.stop())));
  for (const [name, room] of Object.entries(rooms)) {
    test(`${name}: every state is whole, readable in light and dark, said once and without marks of the machine`, {skip}, async t => {
      const jobs = Object.entries(all), found = [], least = {light: Infinity, dark: Infinity};
      await Promise.all(benches.map(async bench => {
        for (let job = jobs.shift(); job; job = jobs.shift()) {
          const [state, {given, how, steps}] = job;
          await bench.open(given(), {...room, ...how});
          await steps(bench);
          const seen = await look(bench.tab, room);
          await bench.tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: "dark"}]}); // The places are the same, only the colors change.
          const dark = await bench.tab.run(contrasts);
          assert.ok(seen.count > 5 && seen.words > 3 && dark.count === seen.words, `${state}: ${seen.count} parts, ${seen.words} words and ${dark.count} in the dark`);
          assert.deepEqual(bench.tab.problems, [], state);
          found.push(...[...seen.faults, ...dark.weak.map(text => `hard to read in the dark: ${text}`)].map(fault => `${state}: ${fault}`));
          Object.assign(least, {light: Math.min(least.light, seen.least), dark: Math.min(least.dark, dark.least)});
        }
      }));
      assert.deepEqual(found.sort(), []);
      t.diagnostic(`lowest contrast ${least.light.toFixed(2)} light, ${least.dark.toFixed(2)} dark`);
    });
  }
}
