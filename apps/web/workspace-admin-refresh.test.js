import assert from "node:assert/strict";
import {test} from "node:test";
import {enter, open, refreshed, skip} from "./testing/workspace-admin-refresh.js";

async function save(page, key, expected) {
  await page.locator('[data-key="' + key + '"]').click();
  await page.waitForFunction(() => state.calls.at(-1).kind === "admin_propose");
  const {calls, versions} = await page.evaluate(() => ({calls: state.calls, versions: state.versions}));
  const [draft, proposal] = calls.slice(-2);
  assert.equal(draft.kind, "admin_draft");
  assert.deepEqual(JSON.parse(draft.values), expected);
  assert.equal(draft.snapshot, versions.at(-3));
  assert.equal(proposal.snapshot, versions.at(-2));
  assert.equal(proposal.control, key);
  assert.equal(calls.filter(x => x.kind === "admin_propose").length, 1);
  assert.equal(new Set(versions).size, versions.length);
}

for (const frame of ["change", "reset"]) {
  test("Settings keeps unsent text before debounce across " + frame, {skip}, async t => {
    const page = await open(t, "settings");
    await enter(page, "Edited", frame);
    await refreshed(page, "Edited");
    await page.waitForTimeout(330);
    assert.deepEqual(await page.evaluate(() => state.calls.map(x => x.kind)), ["admin_read", "admin_read"]);
    await save(page, "save_identity", {name: "Edited"});
  });

  test("Storage keeps the later edit and cancels a waiting press across " + frame, {skip}, async t => {
    const page = await open(t, "storage");
    await page.evaluate(() => { state.hold = "admin_draft"; });
    await enter(page, "1");
    await enter(page, "15");
    await page.evaluate(type => {
      state.old = document.querySelector("form");
      state.old.requestSubmit();
      state.frame(type);
    }, frame);
    await page.waitForFunction(() => !state.old.isConnected);
    await page.evaluate(() => { state.old.requestSubmit(); state.release(); });
    await refreshed(page, "15");
    const calls = await page.evaluate(() => state.calls);
    assert.deepEqual(calls.map(x => x.kind), ["admin_read", "admin_draft", "admin_read"]);
    assert.deepEqual(JSON.parse(calls[1].values), {keep: "1"});
    await save(page, "save_retention", {keep: "15"});
  });
}

test("a second refresh during a read retains edits without reusing the interrupted version", {skip}, async t => {
  const page = await open(t, "settings");
  await page.evaluate(() => { state.hold = "admin_read"; });
  await enter(page, "Protected", "reset");
  await page.waitForFunction(() => state.release);
  await page.evaluate(() => { state.frame("change"); });
  await page.waitForFunction(() => !document.querySelector("main"));
  await page.evaluate(() => state.release());
  await refreshed(page, "Protected");
  assert.equal(await page.evaluate(() => state.calls.length), 3);
  await save(page, "save_identity", {name: "Protected"});
});

test("changed facts leave a selectable copy through further frames until dismissal", {skip}, async t => {
  const page = await open(t, "settings");
  await page.evaluate(() => { state.form.display.groups[0].detail = "Changed"; });
  await enter(page, "Protected", "change");
  const copy = page.locator("textarea[readonly]");
  assert.equal(await copy.inputValue(), "Protected");
  assert.equal(await page.locator("input").inputValue(), "Old");
  await page.evaluate(() => state.frame("reset"));
  await page.waitForFunction(() => state.calls.length === 3);
  assert.equal(await copy.inputValue(), "Protected");
  await page.getByText("Dismiss earlier edits").click();
  await page.evaluate(() => state.frame("change"));
  await page.waitForFunction(() => state.calls.length === 4);
  assert.equal(await copy.count(), 0);
});

test("an uncertain proposal is never replayed on refresh", {skip}, async t => {
  const page = await open(t, "settings");
  await page.evaluate(() => { state.hold = "admin_propose"; });
  await page.locator('[data-key="save_identity"]').click();
  await page.waitForFunction(() => state.release);
  await page.evaluate(() => state.frame("change"));
  await page.waitForFunction(() => !document.querySelector("input"));
  await page.evaluate(() => state.release());
  await refreshed(page, "Old");
  assert.deepEqual(await page.evaluate(() => state.calls.map(x => x.kind)), ["admin_read", "admin_propose", "admin_read"]);
});

test("a fresh scope with the same title never inherits pending Storage text", {skip}, async t => {
  const page = await open(t, "storage");
  await page.evaluate(() => { state.hold = "admin_draft"; });
  await enter(page, "1");
  await enter(page, "15", "reset");
  await page.waitForFunction(() => !document.querySelector("input"));
  await page.evaluate(() => { state.form.display.scope = "two"; state.release(); });
  await refreshed(page, "1");
  assert.equal(await page.evaluate(() => state.calls.some(x => x.kind === "admin_propose")), false);
});

test("a replacement Settings target clears unsent fields even if the title matches", {skip}, async t => {
  const page = await open(t, "settings");
  await page.evaluate(() => { state.form.display.scope = "other"; });
  await enter(page, "Protected", "reset");
  await refreshed(page, "Old");
  assert.equal(await page.locator("textarea").count(), 0);
});

for (const reason of ["revoked", "repeat"]) {
  test("a " + reason + " read drops edits and controls", {skip}, async t => {
    const page = await open(t, "settings");
    await page.evaluate(key => { state[key] = true; }, reason);
    await enter(page, "Protected", "change");
    await page.waitForFunction(() => state.calls.at(-1).kind === "failed");
    assert.equal(await page.locator("body").innerText(), "Page unavailable. Choose Retry in Checklist or reopen this page.");
    assert.equal(await page.evaluate(() => window.__checklistPage), undefined);
  });
}

test("close during a refresh prevents a late read from restoring edits", {skip}, async t => {
  const page = await open(t, "settings");
  await page.evaluate(() => { state.hold = "admin_read"; });
  await enter(page, "Protected", "reset");
  await page.waitForFunction(() => state.release);
  await page.evaluate(() => { dispatchEvent(new Event("pagehide")); state.release(); });
  assert.equal(await page.locator("body").innerText(), "");
  assert.deepEqual(await page.evaluate(() => state.calls.map(x => x.kind)), ["admin_read", "admin_read"]);
});

for (const area of ["intake", "rounds"]) {
  test(area + " restores text only while the target still matches", {skip}, async t => {
    const page = await open(t, area);
    await enter(page, "Protected", "change");
    await refreshed(page, "Protected");
    await page.evaluate(() => {
      Object.assign(state.form.display, {target: "two", roundName: "Other"});
      state.frame("reset");
    });
    await page.waitForFunction(() => state.calls.length === 3);
    await refreshed(page, "Old");
    assert.deepEqual(await page.evaluate(() => state.calls.map(x => x.kind)), ["admin_read", "admin_read", "admin_read"]);
  });
}
