import assert from "node:assert/strict";
import {writeFileSync} from "node:fs";
import {test} from "node:test";
import {Tab, findBrowser} from "./testing/browser.js";
import {servePage} from "./testing/take-server.js";
import {packageDirectory} from "./testing/web-core.js";
import {AccessRequired} from "./read.js";
import {projectSelector} from "./routes.js";
import {readInfoPart} from "./workspace-info.js";

const project = "alpine", signal = new AbortController().signal;
const sample = {
  decodeProjectDetail: {id: project, selector: projectSelector(project), revision: "9", archived: false, symbol: "gamecontroller", name: "Alpine",
    key_prefix: "AL", brief: "Publish a pocket guide to the northern trails. Keep it easy to use in poor weather and without a signal.",
    pinned_decisions: [{text: "Show walking time beside distance."}, {text: "Use local names on every map."}],
    origin: "Created in Checklist", workspace_label: "Trail guides", cleanup: ["Retain closed work for 90 days."],
    required_gates: ["Independent review", "Map accuracy"], overrides: ["Printed maps require an editor."]},
  decodePolicy: {project_id: project, revision: "2", text: "Check trail conditions with a local guide before publication.",
    rules: ["Keep a source for every change.", "Record the date of the last survey."],
    allowed_providers: ["Claude", "Codex"], roles: [{role: "Writer", providers: ["Claude", "Codex"], preferred_provider: "Claude"},
      {role: "Reviewer", providers: ["Codex"]}], routing_preset: "Standard", review_batch_policy: "One route at a time"},
  decodeTaxonomy: {project_id: project, revision: "5",
    statuses: [{name: "Planned", color: "#897654", category: "queued"}, {name: "Writing", color: "#198266", category: "active"},
      {name: "Checking", color: "#4488ee", category: "review"}, {name: "Printed", color: "#996633", category: "done", retired: true}],
    tags: [{name: "Trail maps", color: "#36b2be"}, {name: "Safety", color: "#c57325"}, {name: "Spring survey", retired: true}]},
};

test("opt-in project display read, policy and taxonomy use separate revisions and exact existing decoders", async () => {
  const calls = [], reader = {json: async (path, decoder, scope) => {
    calls.push({path, decoder, scope});
    return {data: {item: sample[decoder]}};
  }};
  const base = "/v1/projects/" + projectSelector(project);
  for (const name of ["project", "policy", "taxonomy"]) assert.ok((await readInfoPart(reader, project, name, signal)).value.data);
  assert.deepEqual(calls.map(row => row.path), [base + "?view=info", base + "/policy", base + "/taxonomy"]);
  assert.deepEqual(calls.map(row => row.decoder), Object.keys(sample));
  assert.ok(calls.every(row => row.scope.project_id === project));
  await readInfoPart(reader, project, "project", signal, {extended: false});
  assert.equal(calls.at(-1).path, base);
  assert.ok((await readInfoPart(reader, project, "policy", signal, {minimum: "3"})).value.error);
  assert.ok((await readInfoPart(reader, "crossed", "taxonomy", signal)).value.error);
});

test("a wrong icon selector fails its part, an expired session interrupts every part", async () => {
  const item = {...sample.decodeProjectDetail, selector: projectSelector("bay")};
  const reader = {json: async () => ({data: {item}})};
  assert.ok((await readInfoPart(reader, project, "project", signal)).value.error);
  await assert.rejects(readInfoPart({json: () => { throw new AccessRequired(); }}, project, "project", signal), AccessRequired);
});

async function infoFixture(values) {
  const {workspaceInfo} = await import("/workspace-info.js");
  const {el} = await import("/dom.js");
  const root = el("main", {className: "pane", attrs: {id: "main", "aria-label": "Project Info", tabindex: -1}});
  document.body.style.setProperty("min-height", "100dvh");
  document.body.replaceChildren(el("a", {className: "skip-link", text: "Skip to main content", attrs: {href: "#main"}}), root);
  window.values = values;
  window.reads = [];
  window.failPolicy = true;
  const timer = window.setTimeout;
  window.setTimeout = (fn, ms, ...args) => timer(fn, ms === 15000 && window.short ? 80 : ms, ...args);
  window.show = async desktop => {
    window.info?.dispose();
    window.info = workspaceInfo(root, {project: "alpine", openProject: id => { window.tickets = id; },
      desktop: desktop && {openSettings: id => { window.settings = id; }},
      reader: {json: async (path, decoder, scope, signal) => {
        reads.push(decoder);
        if (window.slow === decoder) await new Promise((_, fail) => signal.addEventListener("abort", () => fail(signal.reason)));
        if (window.offline) throw new Error("Temporary failure");
        if (decoder === "decodePolicy" && failPolicy) throw new Error("sensitive");
        if (decoder === "decodeProjectDetail" && window.hold) {
          window.held = signal;
          await new Promise(done => { window.resume = done; });
        }
        return {data: {item: structuredClone(values[decoder])}};
      }}});
    return info.ready;
  };
  window.find = selector => document.querySelector(selector);
  return show(false);
}

async function sizes(tab, width, dark, scale = 1, zoom = 1, state = "info") {
  await tab.send("Emulation.setDeviceMetricsOverride", {width: width / zoom, height: 900, mobile: false, deviceScaleFactor: zoom});
  await tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: dark ? "dark" : "light"}]});
  const height = await tab.run(value => {
    document.documentElement.style.setProperty("--text-scale", value);
    if (document.documentElement.scrollWidth > innerWidth) throw new Error("Project Info overflow");
    if ([...document.querySelectorAll("button")].some(button => button.offsetHeight < 24)) throw new Error("Target too small");
    return document.documentElement.scrollHeight;
  }, scale);
  const folder = process.env.CHECKLIST_WORKSPACE_SHOTS;
  if (folder && scale === 1 && zoom === 1 && width !== 900) {
    const clip = {x: 0, y: 0, width, height, scale: 1};
    const {data} = await tab.send("Page.captureScreenshot", {clip, captureBeyondViewport: true});
    writeFileSync(`${folder}/${state}-${width}-${dark ? "dark" : "light"}.png`, Buffer.from(data, "base64"));
  }
}

async function webInfo(tab) {
  assert.notEqual(await tab.run(infoFixture, sample), true, "one section failed");
  const text = await tab.run(() => find("main").innerText);
  assert.match(text, /Alpine/);
  assert.match(text, /Retry/);
  await sizes(tab, 320, false, 1, 1, "info-partial");
  assert.match(text, /Safety/);
  assert.doesNotMatch(text, /sensitive|Project settings|Created in Checklist|Trail guides|revision|#897654/);
  assert.equal(await tab.run(() => document.querySelectorAll("input,textarea,select,form,details").length), 0);
  await tab.run(() => { window.failPolicy = false; find('[data-key="retry:policy"]').click(); });
  await tab.until("effective rules", () => find("main").innerText.includes("One route at a time"));
  assert.deepEqual(await tab.run(() => reads), [...Object.keys(sample), "decodePolicy"]);
  const loaded = await tab.run(() => find("main").innerText);
  for (const fact of ["Active", "AL", "Map accuracy", "Writer", "Reviewer", "prefers Claude", "Printed maps require an editor.",
    "Show walking time", "Queued", "Retired"]) assert.ok(loaded.includes(fact), fact);
  assert.deepEqual(await tab.run(() => Array.from(document.querySelectorAll(".taxon .title"), element => element.textContent)),
    ["Planned", "Writing", "Checking", "Printed", "Trail maps", "Safety", "Spring survey"]);
  assert.equal(await tab.run(() => document.querySelectorAll("h1").length), 1);
  assert.equal(await tab.run(() => { find("h1 button").click(); return tickets; }), project);
  for (const dark of [false, true]) await sizes(tab, 320, dark);
}

async function desktopInfo(tab) {
  assert.ok(await tab.run(() => show(true)));
  assert.equal(await tab.run(() => { find('[data-key="settings"]').click(); return settings; }), project);
  for (const dark of [false, true]) await sizes(tab, 1280, dark);
  await sizes(tab, 900, false);
  await sizes(tab, 1280, false, 1, 2);
  await sizes(tab, 320, true, 1.8);
  await tab.run(() => find("summary").focus());
  await tab.send("Input.dispatchKeyEvent", {type: "keyDown", key: "ArrowRight"});
  assert.ok(await tab.run(async () => {
    await info.refresh();
    return find("details").open && document.activeElement === find("summary") && find("details").innerText.includes("Trail guides");
  }));
  await tab.send("Input.dispatchKeyEvent", {type: "keyDown", key: "Escape"});
  assert.equal(await tab.run(() => find("details").open), false);
  assert.ok(await tab.run(async () => {
    values.decodeProjectDetail.icon = {version: "4", object_id: "art", sha256: "bad"};
    await info.refresh();
    return !find("img") && !!find(".wi-symbol svg");
  }));
  assert.ok(await tab.run(async () => {
    values.decodeProjectDetail.icon.sha256 = "a".repeat(64);
    await info.refresh();
    return performance.getEntriesByType("resource").some(entry => entry.name.endsWith("art?object_version=4&sha256=" + "a".repeat(64))) ||
      find("img")?.src.endsWith("art?object_version=4&sha256=" + "a".repeat(64));
  }));
  assert.ok(await tab.run(async () => {
    window.hold = true;
    const reading = info.refresh();
    info.revoke("alpine");
    resume();
    await reading;
    return held.aborted && !find("main").textContent;
  }));
}

test("the shipping Info tab shows two good parts before a slow read finishes and keeps them at deadline", async t => {
  const {installDom} = await import("./testing/fake-dom.js");
  installDom();
  const {loadInfo} = await import("./info-page.js"), {Lane} = await import("./loader.js"), {ui} = await import("./layout.js");
  const original = globalThis.setTimeout;
  t.mock.method(globalThis, "setTimeout", (fn, ms) => original(fn, ms === 15000 ? 90 : ms));
  const app = {state: {project, surface: "project", tab: "info", filters: {}}, deck: {place() {}}, shelf: {},
    reader: {json: async (path, decoder, scope, signal) => {
      if (decoder === "decodePolicy") await new Promise((_, fail) => signal.addEventListener("abort", () => fail(signal.reason)));
      return {data: {item: sample[decoder]}};
    }}};
  const pending = new Lane().run(signal => loadInfo({app, clear() {}}, signal, "initial")).catch(error => error);
  await new Promise(resolve => setImmediate(resolve));
  const before = ui.list.textContent;
  await pending;
  for (const text of [before, ui.list.textContent]) assert.match(text, /pocket guide.*Trail maps/);
  assert.match(ui.list.textContent, /Retry/);
  assert.doesNotMatch(ui.list.textContent, /Loading/);
});

test("the shipping Info tab forgets earlier parts on session loss, including pending reads", async () => {
  const {installDom} = await import("./testing/fake-dom.js");
  installDom();
  const {loadInfo} = await import("./info-page.js"), {ui} = await import("./layout.js");
  let release;
  const app = {state: {project, surface: "project", tab: "info", filters: {}}, deck: {place() {}}, shelf: {},
    reader: {json: async (path, decoder) => ({data: {item: sample[decoder]}})}};
  const pane = {app, clear() {}};
  await loadInfo(pane, signal, "initial");
  app.reader.json = async () => { throw new Error("Offline"); };
  await loadInfo(pane, signal, "refresh");
  assert.match(ui.list.textContent, /pocket guide.*earlier information.*One route.*Trail maps/);
  app.reader.json = async (path, decoder) => {
    if (decoder === "decodeTaxonomy") await new Promise(resolve => { release = resolve; });
    if (decoder === "decodePolicy") throw new AccessRequired();
    return {data: {item: sample[decoder]}};
  };
  await assert.rejects(loadInfo(pane, signal, "refresh"), AccessRequired);
  release();
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(ui.list.textContent, "");
});

async function reviewChecks(t, tab) {
  await t.test("all ten desktop symbols are drawn and unknown names fall back to a single letter", async () => {
    const icons = await tab.run(async () => {
      const result = [];
      for (const symbol of ["folder", "checklist", "gamecontroller", "app", "leaf", "tram", "sparkles", "hammer", "moon.stars", "film", "unrecognized"]) {
        values.decodeProjectDetail.symbol = symbol;
        await info.refresh();
        result.push(find(".wi-symbol svg") ? "glyph" : find(".wi-symbol").textContent);
      }
      values.decodeProjectDetail.symbol = "gamecontroller";
      await info.refresh();
      return result;
    });
    assert.deepEqual(icons, [...Array(10).fill("glyph"), "A"]);
    assert.doesNotMatch(await tab.run(() => find("main").innerText), /Category:|gamecontroller/);
  });
  await t.test("a failed background refresh keeps all three parts and Retry", async () => {
    await tab.run(async () => { window.offline = true; await info.refresh(); });
    assert.match(await tab.run(() => find("main").textContent), /pocket guide.*One route.*Trail maps/);
    assert.equal(await tab.run(() => document.querySelectorAll('[data-key^="retry:"]').length), 3);
    await sizes(tab, 1280, true, 1, 1, "info-stale");
  });
  await t.test("a slow section becomes retryable on the shared deadline", async () => {
    await tab.run(async () => { window.short = true; window.offline = false; window.slow = "decodePolicy"; await show(false); });
    assert.match(await tab.run(() => find("main").innerText), /Retry/);
    assert.doesNotMatch(await tab.run(() => find("main").innerText), /Loading/);
  });
  await tab.run(() => { window.slow = null; window.short = false; });
}

test("Chromium Project Info preserves independent sections, scoped settings, keyboard and exact artwork", async t => {
  const fixture = await servePage(packageDirectory(), new Map());
  t.after(fixture.close);
  const tab = await Tab.open(findBrowser());
  t.after(() => tab.close());
  await tab.send("Page.navigate", {url: fixture.origin + "/style.css"});
  await tab.until("static document", () => document.readyState === "complete" && location.pathname === "/style.css");
  await tab.run(async styles => {
    await Promise.all(styles.map(href => new Promise(resolve => {
      const link = document.createElement("link");
      Object.assign(link, {href, rel: "stylesheet", onload: resolve});
      document.head.append(link);
    })));
  }, ["tokens.css", "style.css", "workspace-info.css"]);
  await webInfo(tab);
  await reviewChecks(t, tab);
  await desktopInfo(tab);
  assert.deepEqual(tab.problems, []);
});
