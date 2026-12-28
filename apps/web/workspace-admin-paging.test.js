import assert from "node:assert/strict";
import {test} from "node:test";
import {archive, bytes, calls, field, mib, open, refresh, rounds, skip} from "./testing/workspace-admin-refresh.js";

const ref = index => "items-ABCDEF0123-" + index;
const row = (page, index, name = "items") => field(page, name + "-" + ref(index));
const preset = "clean_large_managed_on_archive";

async function pages(t, section = "group") {
  const form = rounds();
  const rows = Array.from({length: 25}, (_, i) => ({ref: ref(i), title: "Bird " + (i + 1), canCarry: true, canRework: true}));
  Object.assign(form.display, {section, items: rows.slice(0, 24), moves: ["items_next"], groups: []});
  form.proposals.push("clear_link");
  form.drafts.navigate = {...form.drafts.edit_round, move: 32};
  const page = await open(t, "rounds", form);
  await page.evaluate(rows => {
    const host = window.__checklistHost, request = host.request;
    host.request = async (kind, fields) => {
      const response = await request(kind, fields);
      if (fields.control !== "navigate") return response;
      const {move, ...values} = JSON.parse(fields.values);
      if (!["items_next", "items_previous"].includes(move)) throw Error("Unexpected move");
      const forward = move === "items_next";
      // Editor navigation acknowledges all fields, then sends only the new slice.
      Object.assign(state.form.display, {fields: values, section: values.section,
        items: forward ? rows.slice(24) : rows.slice(0, 24), moves: [forward ? "items_previous" : "items_next"]});
      response.payload = JSON.stringify({...state.form, status: "saved", message: ""});
      return response;
    };
  }, rows);
  return page;
}

async function submit(page, action) {
  await field(page, action).click();
  const {last, version} = await page.evaluate(() => ({last: state.calls.at(-1), version: state.versions.at(-2)}));
  assert.equal(last.control, action);
  assert.equal(last.snapshot, version);
  return JSON.parse(last.values);
}

async function selectBoth(t) {
  const page = await pages(t);
  await row(page, 0).press("Space");
  await field(page, "itemsnext").click();
  await row(page, 24).press("Space");
  return page;
}

for (const method of ["change", "reset", "shell", "button"]) {
  test("Round Preview includes both pages after " + method, {skip}, async t => {
    const page = await selectBoth(t);
    await field(page, "decision").selectOption("changes_requested");
    await field(page, "note").fill("Please crop");
    await refresh(page, method);
    assert.deepEqual(await calls(page), ["admin_read", "navigate", "admin_read"]);
    assert.equal(await row(page, 24).isChecked(), true);
    assert.equal(await page.locator("strong").first().innerText(), "2 selected");
    const sent = await submit(page, "preview_group");
    assert.equal(sent.items, [ref(0), ref(24)].join(","));
    assert.equal(sent.decision, "changes_requested");
    assert.equal(sent.note, "Please crop");
  });

  test("Round deselection on Previous stays unchecked through " + method, {skip}, async t => {
    const page = await selectBoth(t);
    await field(page, "itemsprevious").click();
    await row(page, 0).uncheck();
    await refresh(page, method);
    assert.equal(await row(page, 0).isChecked(), false);
    assert.equal((await submit(page, "preview_group")).items, ref(24));
  });
}

test("Round paging with no pending changes or an explicit empty selection", {skip}, async t => {
  const page = await selectBoth(t);
  await field(page, "itemsprevious").click();
  await refresh(page, "reset");
  assert.equal(await row(page, 0).isChecked(), true);
  assert.equal(await page.locator("strong").first().innerText(), "2 selected");
  await page.getByRole("button", {name: "Clear", exact: true}).click();
  await refresh(page, "shell");
  await refresh(page, "button");
  assert.equal(await field(page, "preview_group").isDisabled(), true);
  assert.equal((await submit(page, "edit_round")).items, "");
});

for (const retired of ["off-page", "visible"]) {
  test("Retiring the " + retired + " selection preserves the remaining eligible row", {skip}, async t => {
    const page = await selectBoth(t);
    await page.evaluate(retired => {
      if (retired === "off-page") state.form.display.fields.items = "";
      else state.form.display.items[0].ref = "items-replacement-24";
    }, retired);
    await refresh(page, "reset");
    assert.equal(await field(page, "preview_group").isEnabled(), true);
    assert.equal((await submit(page, "preview_group")).items, retired === "off-page" ? ref(24) : ref(0));
  });
}

for (const selection of ["successors", "rework"]) {
  test("Paged " + selection + " keeps only approved choices for that field", {skip}, async t => {
    const page = await pages(t, selection === "rework" ? "rework" : "successor");
    await row(page, 0, selection).check();
    if (selection === "successors") await row(page, 0, "carry").check();
    await field(page, "itemsnext").click();
    await row(page, 24, selection).check();
    if (selection === "successors") await row(page, 24, "carry").check();
    await refresh(page, "change");
    assert.equal(await row(page, 24, selection).isChecked(), true);
    if (selection === "successors") assert.equal(await row(page, 24, "carry").isChecked(), true);
    await page.evaluate(() => {
      Object.assign(state.form.display.items[0], {canCarry: false, canRework: false});
      state.form.display.fields.carry = "";
    });
    await refresh(page, "button");
    assert.equal(await row(page, 24, selection === "rework" ? "rework" : "carry").count(), 0);
    const sent = await submit(page, "edit_round");
    assert.equal(sent[selection], selection === "rework" ? ref(0) : [ref(0), ref(24)].join(","));
    assert.equal(sent.carry, "");
  });
}

test("Clearing a successor excludes its decision when a different page stays selected", {skip}, async t => {
  const page = await pages(t, "successor");
  await row(page, 0, "successors").check();
  await row(page, 0, "carry").check();
  await field(page, "itemsnext").click();
  await row(page, 24, "successors").check();
  await row(page, 24, "carry").check();
  await field(page, "itemsprevious").click();
  await row(page, 0, "successors").uncheck();
  await refresh(page, "change");
  const sent = await submit(page, "edit_round");
  assert.equal(sent.successors, ref(24));
  assert.equal(sent.carry, ref(24));
});

test("A preview supersedes pending editor choices and cannot replay them on return", {skip}, async t => {
  const page = await selectBoth(t);
  await page.evaluate(() => {
    state.previous = structuredClone(state.form);
    state.form.display.preview = ["First item only"];
    state.form.drafts = {back: {section: 20}};
    state.form.proposals = ["prepare_group"];
    state.frame("reset");
  });
  await page.getByText("First item only").waitFor();
  assert.equal(await page.locator("input").count(), 0);
  await page.evaluate(() => { state.replies = {admin_read: state.previous}; });
  await refresh(page, "button");
  assert.equal(await row(page, 24).isChecked(), false);
  assert.equal((await submit(page, "preview_group")).items, ref(0));
});

async function queuedUnit(t, initial, fresh, method) {
  const page = await open(t, "storage", archive(initial));
  await page.evaluate(admin_read => {
    state.replies = {admin_read};
    state.hold = "admin_draft";
  }, archive({...fresh, preset}));
  await field(page, "edit_archive-preset").selectOption(preset);
  await page.waitForFunction(() => state.release);
  await field(page, "edit_archive-unit").selectOption(initial.unit === "mib" ? "bytes" : "mib");
  await page.evaluate(method => {
    if (method === "shell") void window.__checklistPage.refresh();
    else state.frame(method);
  }, method);
  await page.waitForFunction(() => !document.querySelector("main"));
  await page.evaluate(() => state.release());
  await page.waitForSelector("form");
  assert.deepEqual(await calls(page), ["admin_read", "edit_archive", "admin_read"]);
  return page;
}

for (const [initial, fresh] of [[mib, bytes], [bytes, mib]]) {
  for (const method of ["change", "reset", "shell"]) {
    test("Queued " + fresh.unit + " amounts require a choice after " + method, {skip}, async t => {
      const page = await queuedUnit(t, initial, fresh, method);
      await field(page, "save_archive").click();
      assert.deepEqual(await calls(page), ["admin_read", "edit_archive", "admin_read"]);
      await refresh(page, "change");
      const text = await page.locator("[data-conflict=unit]").innerText();
      for (const pair of [initial, fresh]) {
        assert.ok(text.includes(pair.threshold));
        assert.ok(text.includes(pair.budget));
      }
      const keep = method !== "reset";
      const sent = await submitChoice(page, keep ? "keep-unit" : "current-unit");
      assert.deepEqual(sent, {...(keep ? initial : fresh), preset, unit: fresh.unit});
    });
  }

  test("Matching " + fresh.unit + " amounts really acknowledge the queued choice", {skip}, async t => {
    const page = await queuedUnit(t, initial, {...initial, unit: fresh.unit}, "reset");
    assert.equal(await page.locator("[data-conflict]").count(), 0);
    await field(page, "save_archive").click();
    assert.deepEqual(await calls(page), ["admin_read", "edit_archive", "admin_read", "save_archive"]);
  });
}

async function submitChoice(page, choice) {
  await field(page, choice).click();
  await page.waitForFunction(() => state.calls.length === 5);
  const {sent, version} = await page.evaluate(() => ({sent: state.calls.at(-1), version: state.versions.at(-2)}));
  assert.equal(sent.kind, "admin_draft");
  assert.equal(sent.snapshot, version);
  assert.equal(sent.control, "edit_archive");
  return JSON.parse(sent.values);
}

for (const change of ["search", "item", "ticket"]) {
  test("Round links cannot reuse a ticket with a changed " + change, {skip}, async t => {
    const page = await pages(t, "links");
    await field(page, "item").selectOption(ref(0));
    await field(page, "ticket").selectOption("tickets-1-0");
    await page.evaluate(change => {
      const {display} = state.form;
      if (change === "search") display.fields.query = "replacement";
      else display[change + "s"][0].ref += "-new";
    }, change);
    await refresh(page, "shell");
    assert.equal(await field(page, "link_ticket").isDisabled(), true);
    assert.equal((await submit(page, "edit_round")).ticket, "");
  });
}

test("An off-page ticket link source stays selected and disabled until it returns", {skip}, async t => {
  const page = await pages(t, "links");
  await field(page, "item").selectOption(ref(0));
  await field(page, "itemsnext").click();
  await field(page, "ticket").selectOption("tickets-1-0");
  await refresh(page, "reset");
  assert.equal(await field(page, "item").inputValue(), ref(0));
  assert.equal(await field(page, "link_ticket").isDisabled(), true);
  assert.equal(await field(page, "clear_link").isDisabled(), true);
  await field(page, "itemsprevious").click();
  assert.equal(await field(page, "item").inputValue(), ref(0));
  assert.equal(await field(page, "link_ticket").isEnabled(), true);
});

test("A partial amount change still needs a choice even with a matching unit", {skip}, async t => {
  const fresh = {...mib, unit: "bytes", budget: "51"};
  const page = await queuedUnit(t, mib, fresh, "reset");
  await field(page, "save_archive").click();
  assert.deepEqual(await calls(page), ["admin_read", "edit_archive", "admin_read"]);
  await refresh(page, "shell");
  assert.deepEqual(await submitChoice(page, "keep-unit"), {...mib, unit: "bytes", preset});
});

test("A different incoming unit offers the original pair separately from applying the unit to current numbers", {skip}, async t => {
  const page = await queuedUnit(t, mib, {...mib, threshold: "21"}, "shell");
  await refresh(page, "reset");
  assert.deepEqual(await submitChoice(page, "restore-unit"), {...mib, unit: "bytes", preset});
});
