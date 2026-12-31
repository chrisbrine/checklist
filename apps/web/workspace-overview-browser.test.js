import assert from "node:assert/strict";
import {writeFileSync} from "node:fs";
import {test} from "node:test";
import {Tab, findBrowser, wait} from "./testing/browser.js";
import {servePage} from "./testing/take-server.js";
import {packageDirectory} from "./testing/web-core.js";

function fixture() {
  const projects = [{id: "alpine", name: "Alpine"}, {id: "bay", name: "Bay Studio"}];
  const ticket = (id, title) => ({project_id: "alpine", id: String(id), key: "AL-" + id, title, status_name: "In progress"});
  const requests = ["Choose a map for the guide", "Check the trail markers", "Approve the cover illustration", "Review the credits"]
    .map((title, i) => ({...ticket(i + 1, title), kind: "request", task_key: "AL-" + (i + 1), state: "open"}));
  const page = (rows = []) => ({rows, total: String(rows.length), has_more: false, next_cursor: null, previous_cursor: null});
  const projectsPage = page(projects.map(({id}, index) => ({id, project_id: id, ticket_count: index ? "0" : "7"})));
  const working = [ticket(4, "Finish the ridge route"), ticket(6, "Update distance markers"), ticket(2, "Check winter access")];
  working[0].attempt = {handler: "Claude", state: "ended", last_checkpoint: "2026-12-26T12:02:11.000001+00:00"};
  working[1].attempt = {handler: "Codex", state: "active", last_checkpoint: "2026-12-26T18:14:42.427520+00:00"};
  const finished = ["Add the trail index", "Correct the map scale", "Record the elevation", "Update the guide"].map((name, i) => ({
    ...ticket(10 + i, name), completed_at: "2026-12-26T17:30:00Z"}));
  const reviews = [finished[0], ticket(20, "Verify trail conditions"), ticket(21, "Check the legend")].map(row => ({
    ...row, task_id: row.id, verdict: "pass", id: "result-" + row.id, created_at: "2026-12-26T17:25:00Z"}));
  const groups = {project_counts: projectsPage, needs_recovery: page([working[0]]), needs_quiet: page([working[1]]),
    needs_active: page([ticket(7, "Prepare the print edition")]), needs_review: page([working[1]]), needs_pickup: page(),
    recent_reviews: page(reviews), completed_since: page(finished)};
  groups.needs_active.rows[0].attempt = {handler: "Claude", state: "active", last_checkpoint: "2026-12-26T18:58:03.106530+00:00"};
  return {projects, requests, groups};
}

async function mount(data) {
  const {$m: ws} = await import("/workspace-boot.js");
  const {workspaceOverview} = ws["workspace-overview.js"];
  const {overviewDigest} = ws["workspace-overview-digest.js"];
  const {CursorReset, $m: base} = await import("/read.js");
  const {el} = base["dom.js"];
  window.one = selector => document.querySelector(selector);
  window.byKey = key => one('[data-key="' + key + '"]');
  window.hit = key => byKey(key).click();
  window.type = value => {
    const box = one("input");
    box.focus();
    box.value = value;
    box.dispatchEvent(new Event("input"));
  };
  const root = el("main", {className: "pane", attrs: {id: "main", tabindex: -1, "aria-label": "Overview"}});
  document.body.style.setProperty("min-height", "100dvh");
  document.body.replaceChildren(el("a", {text: "Skip to main content", className: "skip-link", attrs: {href: "#main"}}),
    el("span", {text: "3", className: "visually-hidden", attrs: {id: "global-badge"}}), root);
  const {projects, requests, groups} = data;
  window.calls = [];
  window.opened = [];
  window.groups = groups;
  window.time = Date.parse("2026-12-26T19:00:00Z");
  Date.now = () => time;
  const timer = window.setTimeout;
  window.setTimeout = (fn, ms, ...args) => timer(fn, ms === 15000 && window.fast ? 100 : ms, ...args);
  window.digest = overviewDigest(() => time);
  const open = (...args) => opened.push(args);
  const read = async (query, signal) => {
    calls.push(query);
    const {surface} = query;
    if (window.hang === surface) return new Promise((_, fail) => signal.addEventListener("abort", () => fail(signal.reason)));
    if (window.offline) throw new Error("Temporary failure");
    if (surface === "request") return {item: {summary: {...requests[0], status: "open"}, description: "Use the <north> map."}};
    if (surface === "overview") return {schema_version: 1, workspace_version: 1, surface, groups};
    if (surface !== "summary") return {workspace_version: 1, surface, ...groups[surface]};
    return search(query, signal);
  };
  async function search({text, cursor}, signal) {
    if (window.fail) throw new Error("Temporary failure");
    if (text === "slow") await new Promise(done => { window.resume = done; window.old = signal; });
    if (cursor && window.reset) throw new CursorReset();
    return matches(text, cursor);
  }
  function matches(text, cursor) {
    const rows = window.revoked ? [] : requests.slice(0, text ? 1 : 3);
    const tasks = text ? groups.needs_active.rows : [], next = text === "pages" && !cursor;
    return {schema_version: 1, tickets_page: {tickets_available: true, requests_available: true, overview_snoozed_count: window.snoozed,
      overview_requests: rows, overview_request_count: String(text || !rows.length ? rows.length : 4),
      tasks, matched_count: text === "pages" ? "2" : String(tasks.length), has_more: next,
      next_cursor: next ? "more" : null, previous_cursor: cursor ? "before" : null}};
  }
  window.visit = async () => {
    window.surface?.dispose();
    window.surface = workspaceOverview(root, {projects, read, digest, snoozed: "1", openProject: open, openTicket: open, openInbox: open});
    return surface.ready;
  };
  return visit();
}

async function layout(tab, width, dark, scale = 1, zoom = 1, state = "overview") {
  await tab.send("Emulation.setEmulatedMedia", {features: [{name: "prefers-color-scheme", value: dark ? "dark" : "light"},
    {name: "prefers-reduced-motion", value: "reduce"}]});
  await tab.send("Emulation.setDeviceMetricsOverride", {width: width / zoom, height: 1060, deviceScaleFactor: zoom, mobile: false});
  const result = await tab.run(value => {
    document.documentElement.style.setProperty("--text-scale", value);
    const buttons = Array.from(document.querySelectorAll("button")).filter(node => node.getClientRects().length);
    const groups = one(".ov-groups");
    return [document.documentElement.scrollWidth <= innerWidth, buttons.every(node => node.offsetHeight >= 24),
      groups.getClientRects().length ? getComputedStyle(groups).gridTemplateColumns.split(" ").length : Number(one("aside").offsetWidth > 0)];
  }, scale);
  assert.deepEqual(result, [true, true, width / zoom >= 1100 * scale ? 2 : 1]);
  const folder = process.env.CHECKLIST_WORKSPACE_SHOTS;
  if (folder && scale === 1 && zoom === 1 && width !== 900) {
    const height = await tab.run(() => document.documentElement.scrollHeight);
    const {data} = await tab.send("Page.captureScreenshot", {captureBeyondViewport: true, clip: {x: 0, y: 0, width, height, scale: 1}});
    writeFileSync(`${folder}/${state}-${width}-${dark ? "dark" : "light"}.png`, Buffer.from(data, "base64"));
  }
}

async function keyboard(tab) {
  const key = key => tab.send("Input.dispatchKeyEvent", {type: "keyDown", key, code: key, text: key === "Enter" ? "\r" : "", windowsVirtualKeyCode: key === "Enter" ? 13 : 27});
  await tab.run(() => one(".ov-request").focus());
  await key("Enter");
  await tab.until("the request", () => one("aside").innerText.includes("Use the <north> map."));
  assert.equal(await tab.run(() => document.activeElement.dataset.key), "preview");
  await tab.run(() => hit("open"));
  assert.deepEqual(await tab.run(() => opened.pop()), ["alpine", "request", "1"]);
  await key("Escape");
  assert.ok(await tab.run(() => document.activeElement === one(".ov-request")));
  await tab.run(() => one(".ov-projects summary").click());
  await tab.until("project list", () => one(".ov-projects").open);
  assert.ok(await tab.run(async () => {
    const first = one('[data-group="working"] .ov-ticket');
    await surface.refresh();
    return one(".ov-projects").open && first === one('[data-group="working"] .ov-ticket');
  }));
  await tab.run(() => one('[data-group="projects"] .ov-row').click());
  assert.deepEqual(await tab.run(() => opened.pop()), ["alpine"]);
  await tab.run(() => hit("needs_review"));
  await tab.until("review list", () => !!byKey("back"));
  assert.equal(await tab.run(() => document.activeElement.dataset.key), "heading:focused");
  await tab.run(() => one(".ov-ticket").click());
  assert.deepEqual(await tab.run(() => opened.pop()), ["alpine", "6"]);
  await tab.run(() => hit("back"));
  await tab.until("review entry focus", () => document.activeElement === byKey("needs_review"));
}

async function searches(tab) {
  await tab.run(() => { calls.length = 0; type("sl"); type("slow"); });
  await wait(100);
  assert.equal(await tab.run(() => calls.length), 0);
  await tab.until("pending read", () => Boolean(window.resume));
  await tab.run(() => { type("print"); resume(); });
  await tab.until("matches", () => Boolean(one('[data-group="matches"]')));
  assert.deepEqual(await tab.run(() => [old.aborted, calls.map(c => c.text), one("#global-badge").textContent,
    one("h3").textContent, Boolean(one('[data-group="digest"]'))]), [true, ["slow", "print"], "3", "In progress", false]);
  await tab.run(() => type("pages"));
  await tab.until("next", () => Boolean(byKey("next")));
  await tab.run(() => hit("next"));
  await tab.until("previous", () => Boolean(byKey("previous")));
  await tab.run(() => { window.reset = true; hit("previous"); });
  await tab.until("cursor reset", () => Boolean(byKey("next")));
  assert.deepEqual(await tab.run(() => calls.slice(-2).map(c => c.cursor)), ["before", null]);
  await tab.run(() => type(""));
  await tab.until("original digest", () => Boolean(byKey("completed_since")));
  assert.equal(await tab.run(() => calls.at(-1).since), "2026-12-25T19:00:00.000Z");
}

async function digestVisits(tab) {
  assert.equal(await tab.run(() => Boolean(byKey("clear"))), false);
  await tab.run(async () => { time += 60000; await visit(); });
  assert.equal(await tab.run(() => calls.at(-1).since), "2026-12-25T19:00:00.000Z");
  await tab.run(() => hit("completed_since"));
  await tab.until("four completions", () => Boolean(byKey("clear")));
  assert.deepEqual(await tab.run(() => [document.querySelectorAll(".ov-ticket").length, calls.at(-1).cursor, calls.at(-1).limit]), [4, null, 50]);
  await tab.run(() => { time += 60000; hit("clear"); });
  await tab.until("advanced cutoff", () => calls.at(-1).since === "2026-12-26T19:02:00.000Z");
  assert.equal(await tab.run(() => document.activeElement.dataset.key), "heading:digest");
  await tab.run(async () => {
    groups.completed_since.rows.pop();
    groups.completed_since.total = "3";
    time += 60000;
    window.fail = true;
    await visit();
  });
  assert.equal(await tab.run(() => Boolean(byKey("clear"))), false);
  await tab.run(() => { window.fail = false; byKey("retry:summary").click(); });
  await tab.until("a complete digest", () => Boolean(byKey("clear")));
  assert.equal(await tab.run(() => digest.begin(null).since), "2026-12-26T19:03:00.000Z");
}

async function revocation(tab) {
  await tab.run(() => { window.resume = null; type("slow"); });
  await tab.until("old search", () => !!window.resume);
  assert.ok(await tab.run(async () => {
    window.revoked = true;
    for (const page of Object.values(groups)) {
      page.rows = page.rows.filter(row => row.project_id === "bay");
      page.total = String(page.rows.length);
    }
    const loading = surface.revoke("alpine");
    const clean = !one("main").textContent.includes("Alpine") && !one(".ov-ticket") && old.aborted;
    resume();
    await loading;
    return clean && !one("main").textContent.includes("Alpine") && !one(".ov-request") && !one("input").value;
  }));
  assert.equal(await tab.run(() => Boolean(one('[data-group="requests"]'))), false);
  assert.ok(await tab.run(() => { surface.revoke("bay"); return !one("main").textContent; }));
}

async function recoveryTests(t, tab) {
  await t.test("a summary deadline shows Retry, with the other groups intact", async () => {
    const text = await tab.run(async () => { window.hang = "summary"; window.fast = true; await visit(); return one("main").innerText; });
    assert.match(text, /Retry/);
    assert.match(text, /Bay Studio/);
  });
  await t.test("a pending preview always has Back, even on a phone after timeout", async () => {
    await tab.send("Emulation.setDeviceMetricsOverride", {width: 320, height: 1060, deviceScaleFactor: 1, mobile: false});
    await tab.run(async () => { window.hang = "request"; await visit(); one(".ov-request").click(); });
    const pending = await tab.run(() => !!byKey("close"));
    await wait(200);
    assert.deepEqual(await tab.run(() => [!!byKey("close"), !!byKey("retry:request")]), [true, true]);
    assert.ok(pending);
    await layout(tab, 320, true, 1, 1, "preview-timeout");
  });
  await t.test("temporary refresh failures keep the open preview and all known groups", async () => {
    await tab.run(async () => { window.hang = null; await visit(); one(".ov-request").click(); });
    await tab.until("preview", () => !!byKey("open"));
    const result = await tab.run(async () => {
      window.offline = true;
      await surface.refresh();
      return [!!one(".ov-ticket"), one("aside").innerText.includes("Use the <north> map."), !!byKey("retry:request"), !!byKey("clear")];
    });
    assert.deepEqual(result, [true, true, true, false]);
    await layout(tab, 1280, false, 1, 1, "overview-stale");
  });
  await t.test("a passive refresh takes new snoozes and stays silent", async () => {
    await tab.run(async () => { window.offline = false; await visit(); window.snoozed = "2"; one('[role="status"]').textContent = ""; await surface.refresh(); });
    assert.match(await tab.run(() => one('[data-group="requests"] .ov-head').innerText), /4 total · 2 snoozed/);
    assert.equal(await tab.run(() => one('[role="status"]').textContent), "");
    await tab.run(() => { window.snoozed = undefined; });
  });
  await t.test("keyboard selection keeps the project menu focused", async () => {
    await tab.run(() => one("select").focus());
    await tab.send("Input.dispatchKeyEvent", {type: "keyDown", key: "ArrowDown", windowsVirtualKeyCode: 40});
    assert.ok(await tab.run(() => one("select").value === "alpine" && document.activeElement === one("select")));
  });
  await tab.run(() => { window.fast = window.offline = false; window.hang = window.snoozed = undefined; return visit(); });
}

test("Chromium Overview parity, keyboard, search, clear, responsive sizes and scope loss", async t => {
  const server = await servePage(packageDirectory(), new Map());
  t.after(() => server.close());
  const tab = await Tab.open(findBrowser());
  t.after(() => tab.close());
  await tab.send("Page.navigate", {url: server.origin + "/style.css"});
  await tab.until("static origin", () => location.pathname === "/style.css" && document.readyState === "complete");
  await tab.run(async () => {
    for (const href of ["style.css"]) {
      await new Promise(done => document.head.append(Object.assign(document.createElement("link"), {rel: "stylesheet", href, onload: done})));
    }
  });
  await tab.run(mount, fixture());
  await recoveryTests(t, tab);
  assert.deepEqual(await tab.run(() => [document.querySelectorAll("h1").length, one('[data-group="requests"]').innerText.includes("4 total · 1 snoozed"),
    Array.from(document.querySelectorAll('[data-group="projects"] .ov-number'), node => node.textContent)]), [1, true, ["7", "0"]]);
  for (const dark of [false, true]) for (const width of [1280, 900, 320]) await layout(tab, width, dark);
  await layout(tab, 1280, false, 1, 2);
  await layout(tab, 1280, false, 1.8);
  await layout(tab, 320, true, 1.8);
  await keyboard(tab);
  await searches(tab);
  await digestVisits(tab);
  await revocation(tab);
  assert.deepEqual(tab.problems, []);
});
