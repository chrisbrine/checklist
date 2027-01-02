import assert from "node:assert/strict";
import {test} from "node:test";
import {fill, openPage, press, project, skip, submit} from "./testing/owner-browser.js";

async function choose(tab, name, value) {
  await tab.run((key, text) => {
    const input = document.querySelector("dialog form").elements.namedItem(key);
    input.value = text;
    input.dispatchEvent(new Event("change", {bubbles: true}));
  }, name, value);
}

async function desktop(tab, capabilities = [], start = {}) {
  await tab.run(async (caps, route) => {
    const {installDesktopAdapter} = await import("./desktop-adapter.js");
    const view = crypto.randomUUID();
    window.requests = [];
    window.saved = new Map();
    let picked = 0;
    window.checklistDrafts = {
      get: async key => saved.get(String(key)),
      set: async (key, text) => saved.set(String(key), text),
      clear: async (key, text) => { if (saved.get(String(key)) === text) saved.delete(String(key)); },
    };
    const transport = async ({operation, version, number, view, place, method, project_id, command_id, path, body}) => {
      const header = {version, number, view};
      if (operation === "open") return {...header, chrome: "app", actions: ["*"], place: "capture", start: route,
        requests: [], capabilities: ["workspaces", ...caps]};
      if (operation === "place") {
        requests.push(place);
        const args = JSON.parse(place.slice(place.indexOf(":") + 1).replace(/^close$/, "null"));
        if (place.startsWith("capture_clipboard:")) return {...header, id: args.id, text: "Clipboard title\nMy notes"};
        if (args?.action === "pick") {
          picked++;
          return {...header, project_id: args.project_id, reference: "local-" + picked, name: "proof-" + picked + ".png"};
        }
        if (args?.action === "attach") return {...header, command_id: args.command_id,
          result: {project_id: args.project_id, task_id: args.task_id, task_revision: args.expected_revision + 3}};
        return header;
      }
      if (!["command", "read"].includes(operation)) return header;
      const response = await fetch(path ?? "/v1/commands/" + method, method ? {method: "POST",
        body: JSON.stringify({project_id, command_id, args: JSON.parse(body)})} : {});
      const data = await response.json();
      if (method) data.proof_kind = "owner_device";
      return {...header, status: response.status, type: "application/json", body: JSON.stringify(data)};
    };
    await installDesktopAdapter({view, transport, throwOnError: true});
  }, capabilities, start);
}

test("Chromium changes project layout, alerts and starter hints with the settings revision", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await press(tab, "Settings");
  await press(tab, "Project settings");
  await press(tab, "Ticket preferences");
  await tab.until("preferences", () => !!document.querySelector('[name="default_kind"]'));
  await submit(tab, {default_kind: "bug", bug_brief: "Steps", bug_outcome: "Effect", asset: false,
    group_by: "epic", order_by: "priority", alert_override: "quiet"});
  assert.equal(sent[0].url, "/v1/commands/project_edit");
  assert.deepEqual(sent[0].args, {expected_revision: 3, default_view: {group_by: "epic", order_by: "priority"},
    alert_override: "quiet", capture_defaults: {enabled_kinds: ["work", "bug", "playtest", "question"], default_kind: "bug",
      starter_overrides: [{kind: "bug", brief_hint: "Steps", outcome_hint: "Effect"}]}});
});

test("Chromium loads defaults, pages Epics, creates one inline and sends only active Bug starters", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await tab.run(id => {
    const original = window.fetch;
    window.fetch = (path, init) => {
      const url = new URL(path, location.href);
      if (url.pathname.endsWith("/settings")) return Response.json({data: {id, capture_defaults: {
        enabled_kinds: ["work", "playtest", "bug"], default_kind: "bug",
        starter_overrides: [{kind: "bug", brief_hint: "What happened?", outcome_hint: "Desired behavior"}]}}});
      if (url.pathname.endsWith("/epics")) {
        const next = url.searchParams.get("cursor") === "opaque+cursor";
        return Response.json({data: {next_cursor: next ? null : "opaque+cursor",
          rows: [{project_id: id, id: next ? "later" : "initial", title: next ? "Second Epic" : "First Epic"}]}});
      }
      return original(path, init);
    };
  }, project);
  await press(tab, "Settings");
  await press(tab, "New ticket");
  await tab.until("Bug hints", () => document.querySelector("dialog [name=brief]").placeholder === "What happened?");
  await press(tab, "Load more Epics");
  await tab.until("later Epic", () => !!document.querySelector('dialog option[value="later"]'));
  await choose(tab, "kind", "playtest");
  await choose(tab, "platform", "hidden value");
  await choose(tab, "kind", "bug");
  await choose(tab, "new_epic_name", "Regression");
  await press(tab, "Create Epic");
  await tab.until("automatic selection", () => document.querySelector("dialog [name=epic_id]").value === "created");
  await submit(tab, {title: "Crash", reproduction: "Open", expected: "Works", actual: "Closed"});
  assert.deepEqual(sent.map(item => item.url.split("/").at(-1)), ["epic_create", "task_create"]);
  assert.equal(sent[1].args.epic_id, "created");
  assert.deepEqual(sent[1].args.starter_fields, {reproduction: "Open", expected: "Works", actual: "Closed"});
  assert.deepEqual(tab.problems, []);
});

test("Chromium restores Playtest and chains two local references by receipt revision before opening the ticket", {skip}, async t => {
  const {tab, sent, media} = await openPage(t, "tickets");
  media.command = () => ({id: "ticket-one", key: "EX-1", project_id: project, revision: 4});
  await desktop(tab, ["capture_clipboard", "capture_reference"], {capture_clipboard: "clipboard-1"});
  await press(tab, "Settings");
  await press(tab, "New ticket");
  await tab.until("clipboard", () => document.querySelector('input[name="title"]')?.value === "Clipboard title");
  await choose(tab, "kind", "playtest");
  await choose(tab, "file_mode", "reference");
  for (const name of ["proof-1.png", "proof-2.png"]) {
    await press(tab, "Choose local file");
    await tab.until("reference", file => document.querySelector("dialog ul").innerText.includes(file), name);
  }
  await choose(tab, "project", "other-project");
  assert.equal(await tab.run(() => document.querySelector("dialog [name=project]").value), project);
  assert.equal(await tab.run(() => document.querySelector("dialog").innerText.includes("Remove local references")), true);
  for (const key of ["build", "platform", "clip", "epic_id"]) await choose(tab, key, key + "-1");
  await tab.run(async () => {
    window.confirm = () => true;
    await window.checklistCloseCapture();
  });
  await tab.until("close", () => requests.includes("window:close"));
  await press(tab, "Settings");
  await press(tab, "New ticket");
  await tab.until("restored draft", () => document.querySelector("dialog [name=build]")?.value === "build-1" &&
    document.querySelectorAll("dialog ul li").length === 2);
  await tab.run(() => document.querySelector("dialog form").dispatchEvent(new KeyboardEvent("keydown", {key: "Enter", metaKey: true})));
  await press(tab, "Open ticket");
  await tab.until("exact ticket", () => !document.querySelector("dialog[open]") && !!document.querySelector('[data-key="detail:more"]'));
  assert.deepEqual(sent[0].args.starter_fields, {build: "build-1", platform: "platform-1", clip: "clip-1"});
  assert.equal(sent.length, 1);
  assert.equal(sent[0].args.brief, "My notes");
  assert.equal(await tab.run(() => document.querySelector("#detail").innerText.includes("ID-1")), true);
  const attached = await tab.run(() => requests.filter(value => value.includes('"action":"attach"'))
    .map(value => JSON.parse(value.slice(value.indexOf(":") + 1))));
  assert.deepEqual(attached.map(a => [a.reference, a.project_id, a.task_id, a.expected_revision]),
    [["local-1", project, "ticket-one", 4], ["local-2", project, "ticket-one", 7]]);
  assert.notEqual(attached[0].command_id, attached[1].command_id);
  assert.ok(!JSON.stringify(sent).includes("local-"));
  assert.deepEqual(tab.problems, []);
});

test("Chromium restores the capture project and refreshes all suggestions without clearing saved values", {skip}, async t => {
  const {tab} = await openPage(t, "tickets");
  await tab.run(async () => {
    const {capture} = await import("./owner-ticket-forms.js");
    const {openActions} = await import("./owner-dialog.js");
    const projects = ["P1", "P2"].map(id => ({id, name: id, writable_actions: ["*"]}));
    const rows = kind => projects.map(({id}) => ({project_id: id, id: id + "-" + kind, name: kind}));
    const facets = {epics: rows("epic"), triages: rows("triage"), tags: rows("tag")};
    const app = {state: {projects, project: "P1"}, main: {page: {data: {tickets_page: {facets}}}},
      run: async () => { throw new Error("Offline"); }};
    window.checklistDrafts = {get: async () => JSON.stringify({
      project: "P2", epic_id: "saved epic", triage_id: "saved triage", tag_ids: "one, two",
    })};
    openActions(app, null, "Capture", [capture(app, "P1")]);
  });
  await tab.until("project restored", () => document.querySelector("dialog [name=project]").value === "P2");
  assert.deepEqual(await tab.run(() => ["epic_id", "triage_id", "tag_ids"].map(name => {
    const field = document.querySelector("dialog form").elements.namedItem(name);
    return [field.value, ...[...field.list.options].map(item => item.value)];
  })), [["saved epic", "P2-epic"], ["saved triage", "P2-triage"], ["one, two", "P2-tag"]]);
  assert.deepEqual(tab.problems, []);
});

test("Chromium pages the authorized project snapshot and never offers a read-only project", {skip}, async t => {
  const {tab} = await openPage(t, "tickets");
  await tab.run(async () => {
    const {capture} = await import("./owner-ticket-forms.js");
    const {openActions} = await import("./owner-dialog.js");
    const projects = Array.from({length: 58}, (_, n) => ({id: "project" + n, name: "Project " + n, writable_actions: n ? ["*"] : []}));
    const app = {state: {projects}, run: async () => { throw new Error("Offline"); }};
    openActions(app, null, "Quick capture", [capture(app, "project1")]);
  });
  const count = () => tab.run(() => document.querySelector("dialog [name=project]").options.length);
  assert.equal(await count(), 50);
  await press(tab, "Load more projects");
  assert.equal(await count(), 57);
  assert.equal(await tab.run(() => !!document.querySelector('dialog option[value="project0"]')), false);
});

test("Chromium inline capture restores starters and removes a dropped file before sending", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await press(tab, "Settings");
  await press(tab, "New ticket");
  await choose(tab, "kind", "bug");
  await choose(tab, "reproduction", "Open project");
  await press(tab, "Close");
  await press(tab, "Settings");
  await press(tab, "New ticket");
  await tab.until("Bug draft", () => document.querySelector("dialog[open] [name=reproduction]")?.value === "Open project");
  await tab.run(() => {
    const dataTransfer = new DataTransfer();
    dataTransfer.items.add(new File(["remove"], "remove.txt"));
    document.querySelector("dialog[open] form").dispatchEvent(new DragEvent("drop", {dataTransfer}));
  });
  assert.ok(await tab.run(() => document.querySelector('dialog[open] [type=file]').closest("details").open));
  await press(tab, "Remove");
  await submit(tab, {title: "Broken", epic_id: "epic"});
  assert.equal(sent.length, 1);
  assert.deepEqual(sent[0].args.starter_fields, {reproduction: "Open project"});
});

test("Quick capture focuses the title, reveals validation and restores optional fields in context", {skip}, async t => {
  const {tab, sent} = await openPage(t, "tickets");
  await press(tab, "Settings");
  await press(tab, "New ticket");
  await tab.until("Epic picker loaded", () => document.querySelector('dialog [aria-label="Choose an Epic"]')?.options.length > 1);
  assert.deepEqual(await tab.run(() => {
    const form = document.querySelector("dialog form");
    const title = document.activeElement;
    const closed = [...form.querySelectorAll("details")].every(item => !item.open);
    form.elements.title.value = "Preserve context";
    const picker = form.querySelector('[aria-label="Choose an Epic"]');
    picker.value = "";
    picker.dispatchEvent(new Event("change", {bubbles: true}));
    form.requestSubmit();
    return [title.name, closed, form.querySelector(".capture-epic").open, document.activeElement.name];
  }), ["title", true, true, "epic_id"]);
  assert.equal(sent.length, 0);
  await tab.run(() => {
    const picker = document.querySelector('dialog [aria-label="Choose an Epic"]');
    picker.value = "epic";
    picker.dispatchEvent(new Event("change", {bubbles: true}));
    document.querySelector("dialog .capture-section summary").click();
  });
  await choose(tab, "priority", "high");
  await press(tab, "Close");
  await press(tab, "Settings");
  await press(tab, "New ticket");
  await tab.until("Epic restored", () => document.querySelector('dialog[open] [aria-label="Choose an Epic"]')?.value === "epic");
  assert.deepEqual(await tab.run(() => {
    const form = document.querySelector("dialog[open] form");
    const options = form.elements.priority.closest("details");
    return [form.elements.title.value, options.open, options.querySelector("summary").textContent];
  }), ["Preserve context", true, "Ticket options · high"]);
  await submit(tab, {});
  assert.deepEqual([sent.length, sent[0].args.priority, sent[0].args.epic_id], [1, "high", "epic"]);
  assert.deepEqual(tab.problems, []);
});

test("A failed Epic picker keeps manual entry and retry available", {skip}, async t => {
  const {tab} = await openPage(t, "tickets");
  await tab.run(() => {
    const original = window.fetch;
    window.fetch = (url, init) => {
      if (!String(url).includes("/epics")) return original(url, init);
      window.fetch = original;
      return Promise.resolve(new Response(null, {status: 503}));
    };
  });
  await press(tab, "Settings");
  await press(tab, "New ticket");
  await tab.until("recoverable picker", () => document.querySelector("dialog .capture-epic")?.open &&
    [...document.querySelectorAll(".capture-choices button")].some(node => node.textContent === "Retry loading Epics" && node.checkVisibility()));
  await press(tab, "Retry loading Epics");
  await tab.until("picker restored", () => document.querySelector('dialog [aria-label="Choose an Epic"]').options.length === 2);
  assert.doesNotMatch(await tab.run(() => document.querySelector(".capture-choices").innerText), /Could not load/);
});
