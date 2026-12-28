import assert from "node:assert/strict";
import {test} from "node:test";
import {model, open, skip} from "./testing/workspace-admin-refresh.js";

const field = (page, name) => page.locator('[data-key="' + name + '"]');
const calls = page => page.evaluate(() => state.calls.map(call => call.control || call.kind));

async function refresh(page, method) {
  const count = await page.evaluate(() => state.versions.length);
  if (method === "button") await field(page, "refresh").click();
  else await page.evaluate(name => name === "shell" ? window.__checklistPage.refresh() : state.frame(name), method);
  await page.waitForFunction(n => state.versions.length > n && document.querySelector("input, textarea"), count);
}

function settings() {
  const identity = model("settings");
  const sections = [{name: "show_identity", label: "Identity"}, {name: "show_context", label: "Context"}];
  Object.assign(identity.display, {sections, section: "show_identity"});
  identity.proposals.push("show_identity", "show_context");
  const brief = {name: "brief", label: "Brief", value: "", kind: "long"};
  const group = {title: "Project brief", draft: "edit_context_0", fields: [brief], actions: [{name: "save_context", label: "Save"}]};
  const context = {display: {...identity.display, section: "show_context", groups: [group]},
    drafts: {edit_context_0: {brief: 32768}}, proposals: ["show_identity", "show_context", "save_context"]};
  return {identity, context};
}

async function navigate(t, fallback) {
  const {identity, context} = settings();
  const page = await open(t, "settings", identity);
  await page.evaluate(replies => { state.replies = replies; }, {show_context: context, admin_read: fallback ?? context});
  await field(page, "show_context").click();
  await field(page, "edit_context_0.brief").fill("Saved nowhere");
  return page;
}

for (const method of ["change", "reset"]) {
  for (const fallback of [false, true]) {
    test("Settings before the first draft on " + method + " with Identity fallback " + fallback, {skip}, async t => {
      const page = await navigate(t, fallback ? settings().identity : null);
      await refresh(page, method);
      await page.waitForTimeout(330);
      assert.deepEqual(await calls(page), ["admin_read", "show_context", "admin_read"]);
      if (fallback) {
        assert.equal(await page.locator("input").inputValue(), "Old");
        assert.equal(await page.locator("textarea[readonly]").inputValue(), "Saved nowhere");
        await refresh(page, "shell");
        assert.equal(await page.locator("textarea[readonly]").inputValue(), "Saved nowhere");
      } else {
        assert.equal(await field(page, "edit_context_0.brief").inputValue(), "Saved nowhere");
        assert.equal(await page.evaluate(() => document.activeElement.name), "brief");
      }
    });
  }
}

test("Settings with withdrawn Context access discards the earlier brief", {skip}, async t => {
  const page = await navigate(t, model("settings"));
  await refresh(page, "reset");
  assert.equal(await page.locator("textarea").count(), 0);
});

function intake(section) {
  const round = section === "round";
  const name = round ? "title" : "text", type = round ? "type" : "source";
  const choice = {ref: crypto.randomUUID(), label: round ? "Sketches" : "Paste lines", selected: true};
  const display = {section, typeName: "Sketches", roundName: "Round", scope: crypto.randomUUID(), fields: {[name]: ""},
    choices: {[type]: [choice]}, rows: []};
  const drafts = {["select_" + type]: {ref: 36}, [round ? "edit_title" : "edit_source"]: {[name]: round ? 256 : 32768}};
  return {display, drafts, proposals: ["home", round ? "create_round" : "preview"]};
}

for (const method of ["change", "reset", "shell"]) {
  for (const section of ["round", "source"]) {
    test("Intake renews " + section + " handles and retains only the same selection on " + method, {skip}, async t => {
      const initial = intake(section);
      const page = await open(t, "intake", initial);
      const fresh = intake(section);
      fresh.display.scope = initial.display.scope;
      await page.evaluate(admin_read => { state.replies = {admin_read}; }, fresh);
      const text = page.locator("[data-draft]");
      await text.fill("Herons");
      await text.evaluate(node => node.setSelectionRange(1, 6, "backward"));
      await refresh(page, method);
      assert.equal(await text.inputValue(), "Herons");
      assert.equal(await text.evaluate(node => node.selectionDirection), "backward");
      assert.equal(await page.locator("select").inputValue(), Object.values(fresh.display.choices)[0][0].ref);
      await page.keyboard.type("awks");
      assert.equal(await text.inputValue(), "Hawks");
      await page.evaluate(admin_read => { state.replies = {admin_read}; }, intake(section));
      await refresh(page, "reset");
      assert.equal(await text.inputValue(), "");
      assert.deepEqual(await calls(page), ["admin_read", "admin_read", "admin_read"]);
    });
  }
}

function rounds() {
  const display = {target: "visit", title: "Round", fields: {}, section: "group",
    items: [{ref: "items-1-0", title: "Herons", canCarry: true, canRework: true}],
    groups: [{ref: "items-1-1", title: "Birds"}], epics: [{ref: "epics-1-0", title: "Water"}],
    tickets: [{ref: "tickets-1-0", title: "Clouds"}]};
  const limits = {section: 20, mode: 12, items: 16384, group: 40, filter: 24, decision: 24, note: 8192, direction: 8192,
    successors: 4096, carry: 4096, title: 512, epic: 40, rework: 4096, ticket: 40, item: 40, query: 512};
  const drafts = {edit_round: limits, preview_group: limits, find_tickets: limits, preview_rework: limits};
  return {display, drafts, proposals: ["approve_direction", "create_successor", "link_ticket"]};
}

for (const method of ["change", "reset", "shell", "button"]) {
  test("Round item, decision and note survive " + method, {skip}, async t => {
    const page = await open(t, "rounds", rounds());
    const box = field(page, "items-items-1-0");
    await box.press("Space");
    await field(page, "decision").selectOption("changes_requested");
    await field(page, "note").fill("More light");
    await refresh(page, method);
    assert.equal(await box.isChecked(), true);
    assert.equal(await field(page, "decision").inputValue(), "changes_requested");
    assert.equal(await field(page, "note").inputValue(), "More light");
    assert.deepEqual(await calls(page), ["admin_read", "admin_read"]);
  });

  test("Round direction keeps the keyboard selection through " + method, {skip}, async t => {
    const page = await open(t, "rounds");
    const direction = field(page, "direction");
    await direction.fill("Go west");
    await direction.evaluate(node => node.setSelectionRange(3, 7));
    await refresh(page, method);
    assert.equal(await direction.inputValue(), "Go west");
    await page.keyboard.type("east");
    assert.equal(await direction.inputValue(), "Go east");
    assert.deepEqual(await calls(page), ["admin_read", "admin_read"]);
  });
}

test("Round controls revalidate dependent choices and never reuse retired handles", {skip}, async t => {
  const page = await open(t, "rounds", rounds());
  const get = name => field(page, name);
  await get("mode").selectOption("group");
  await get("filter").selectOption("stale");
  await get("group").selectOption("items-1-1");
  await get("nav-successor").click();
  await get("successors-items-1-0").check();
  await get("carry-items-1-0").check();
  await get("nav-rework").click();
  await get("epic").selectOption("epics-1-0");
  await get("rework-items-1-0").check();
  await get("nav-links").click();
  await get("item").selectOption("items-1-0");
  await get("ticket").selectOption("tickets-1-0");
  await refresh(page, "change");
  assert.equal(await get("item").inputValue(), "items-1-0");
  assert.equal(await get("ticket").inputValue(), "tickets-1-0");
  await get("nav-successor").click();
  assert.equal(await get("carry-items-1-0").isChecked(), true);
  await get("nav-rework").click();
  assert.equal(await get("epic").inputValue(), "epics-1-0");
  assert.equal(await get("rework-items-1-0").isChecked(), true);
  await get("nav-group").click();
  assert.equal(await get("filter").inputValue(), "stale");
  assert.equal(await get("group").inputValue(), "items-1-1");
  await page.evaluate(() => {
    for (const key of ["items", "groups", "epics", "tickets"]) state.form.display[key][0].ref += "-new";
  });
  await refresh(page, "reset");
  assert.equal(await get("group").inputValue(), "");
  await get("nav-successor").click();
  assert.equal(await get("successors-items-1-0-new").isChecked(), false);
  await get("nav-rework").click();
  assert.equal(await get("epic").inputValue(), "");
  assert.equal(await get("rework-items-1-0-new").isChecked(), false);
  await get("nav-links").click();
  assert.equal(await get("ticket").inputValue(), "");
  assert.equal(await get("item").inputValue(), "");
  assert.deepEqual(await calls(page), ["admin_read", "admin_read", "admin_read"]);
});

function archive(values) {
  const group = {title: "Rules", editor: "edit_archive", values: {preset: "keep_originals", ...values},
    rows: [], facts: [], actions: ["save_archive"]};
  return {display: {title: "Project", scope: "same", groups: [group]},
    drafts: {edit_archive: {threshold: 19, budget: 19, unit: 5, preset: 40}}, proposals: group.actions};
}

const mib = {threshold: "20", budget: "50", unit: "mib"};
const bytes = {threshold: "20971520", budget: "52428801", unit: "bytes"};
for (const [key, initial, value, fresh] of [
  ["threshold", mib, "24", bytes], ["budget", bytes, "50", mib], ["unit", mib, "bytes", {...mib, budget: "52"}],
]) {
  test("Storage requires a choice before changing the meaning of " + key, {skip}, async t => {
    const page = await open(t, "storage", archive(initial));
    const edit = field(page, "edit_archive-" + key);
    await page.evaluate(admin_read => { state.replies = {admin_read}; state.hold = "admin_draft"; }, archive(fresh));
    if (key === "unit") await edit.selectOption(value);
    else {
      await edit.fill("2");
      await edit.fill(value);
    }
    await page.evaluate(() => state.frame("change"));
    await page.waitForFunction(() => !document.querySelector("main"));
    await page.evaluate(() => state.release());
    await page.waitForSelector("form");
    assert.equal(await edit.inputValue(), value);
    await field(page, "save_archive").click();
    assert.deepEqual(await calls(page), ["admin_read", "edit_archive", "admin_read"]);
    const warning = await page.locator("[data-conflict]").innerText();
    assert.match(warning, /MiB/);
    assert.match(warning, /bytes/);
    await field(page, "current-" + key).click();
    await page.waitForFunction(() => state.calls.length === 4);
    const sent = await page.evaluate(() => state.calls.at(-1));
    assert.deepEqual(JSON.parse(sent.values), archive(fresh).display.groups[0].values);
    assert.equal(sent.snapshot, await page.evaluate(() => state.versions[2]));
  });
}

test("A changed Round offer cannot carry the former decision into a later save", {skip}, async t => {
  const page = await open(t, "rounds", rounds());
  await field(page, "items-items-1-0").check();
  await field(page, "decision").selectOption("changes_requested");
  await field(page, "note").fill("More light");
  await page.evaluate(() => { delete state.form.drafts.preview_group; });
  await refresh(page, "reset");
  await field(page, "edit_round").click();
  const values = await page.evaluate(() => JSON.parse(state.calls.at(-1).values));
  assert.equal(values.items, "");
  assert.equal(values.note, "");
  assert.equal(values.decision, "needs_look");
  assert.deepEqual(await calls(page), ["admin_read", "admin_read", "edit_round"]);
});

test("An interrupted visible Round refresh cannot accept a detached press", {skip}, async t => {
  const page = await open(t, "rounds");
  await field(page, "direction").fill("Go west");
  await page.evaluate(() => {
    state.hold = "admin_read";
    state.old = document.querySelector("[data-key=approve_direction]");
    document.querySelector("[data-key=refresh]").click();
  });
  await page.waitForFunction(() => state.release);
  await page.evaluate(() => state.frame("reset"));
  await page.waitForFunction(() => !document.querySelector("main"));
  await page.evaluate(() => state.release());
  await page.waitForSelector("textarea");
  await page.evaluate(() => state.old.click());
  assert.equal(await field(page, "direction").inputValue(), "Go west");
  assert.deepEqual(await calls(page), ["admin_read", "admin_read", "admin_read"]);
});

const actions = {settings: "save_identity", storage: "save_retention", intake: "create_item", rounds: "approve_direction"};
for (const [area, action] of Object.entries(actions)) {
  for (const method of ["change", "reset"]) {
    test(area + " does not carry a queued keyboard press across " + method, {skip}, async t => {
      const page = await open(t, area);
      await page.evaluate(() => { state.hold = "admin_draft"; });
      const input = page.locator("input, textarea").first();
      const value = area === "storage" ? "12" : "Changed";
      await input.fill(value);
      await field(page, action).press("Enter");
      await page.waitForFunction(() => state.release);
      await page.evaluate(name => state.frame(name), method);
      await page.waitForFunction(() => !document.querySelector("main"));
      await page.evaluate(() => state.release());
      await page.waitForFunction(() => state.versions.length === 3 && document.querySelector("input, textarea"));
      assert.equal(await input.inputValue(), value);
      assert.deepEqual(await page.evaluate(() => state.calls.map(call => call.kind)), ["admin_read", "admin_draft", "admin_read"]);
    });
  }
  if (area === "settings") continue; // Covered by the original recovery suite.
  for (const reason of ["revocation", "close"]) {
    test(area + " clears edits on " + reason + " during reread", {skip}, async t => {
      const page = await open(t, area);
      await page.evaluate(() => { state.hold = "admin_read"; });
      await page.locator("input, textarea").first().fill(area === "storage" ? "12" : "Private");
      await page.evaluate(() => state.frame("reset"));
      await page.waitForFunction(() => state.release);
      await page.evaluate(end => {
        if (end === "close") dispatchEvent(new Event("pagehide"));
        else state.revoked = true;
        state.release();
      }, reason);
      await page.waitForFunction(() => !window.__checklistPage);
      assert.equal(await page.locator("body").innerText(), reason === "close" ? "" : "Use Native to continue.");
      assert.equal(await page.evaluate(() => state.calls.some(call => call.kind === "admin_propose")), false);
    });
  }
}
