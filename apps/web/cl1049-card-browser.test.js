import assert from "node:assert/strict";
import {test} from "node:test";
import {fill, openPage, press, skip, submit} from "./testing/owner-browser.js";
import {entry, fence, operation, project, reserved} from "./testing/owner-media-fixture.js";

const picked = "[data-key='pick:i-1:2']";
const form = (tab, name) => tab.until(name, label => {
  const node = document.querySelector("dialog[open] form");
  return node?.getAttribute("aria-label") === label && !node.querySelector("fieldset").disabled;
}, name);

async function key(tab, key, modifiers = 0) {
  for (const type of ["keyDown", "keyUp"]) await tab.send("Input.dispatchKeyEvent", {type, key, modifiers});
}

async function close(tab) {
  await press(tab, "Close");
  await tab.until("closed", () => !document.querySelector("dialog[open]"));
}

async function card(t, chrome) {
  const review = await openPage(t, "media", chrome);
  const {tab, media} = review;
  media.item.agent_suggestions[0].id = media.item.suggestions[0].id = "sug-4";
  await tab.until("Pick", selector => document.querySelector(selector), picked);
  return review;
}

async function writeDraft(tab, text) {
  await tab.run(value => {
    const note = document.querySelector("dialog textarea");
    note.focus();
    note.value = value;
    note.dispatchEvent(new Event("input", {bubbles: true}));
  }, text);
}

async function readFields(tab) {
  return tab.run(() => {
    const {disposition, note, winner_id, suggestion_id} = document.querySelector("dialog[open] form").elements;
    return [disposition?.value, winner_id?.value, note?.value, suggestion_id?.value];
  });
}

for (const chrome of [undefined, "app"]) {
  test("suggested Pick, shared draft, Flag and Keep shortcuts require inspection in " + (chrome ?? "web"), {skip}, async t => {
    const {tab, sent} = await card(t, chrome);
    const label = await tab.run(selector => {
      const node = document.querySelector(selector);
      node.click();
      return [node.ariaLabel, node.getAttribute("aria-keyshortcuts")];
    }, picked);
    assert.match(label[0], /Candidate 2, suggested/);
    assert.equal(label[1], "2");
    await form(tab, "Record decision");
    assert.deepEqual(await readFields(tab), ["accepted", "second", "Choose the second", null]);
    await writeDraft(tab, "Look again");
    await key(tab, "f");
    await fill(tab, {});
    assert.equal(sent.length, 0);
    await close(tab);
    await key(tab, "f");
    await form(tab, "Record decision");
    assert.deepEqual(await readFields(tab), ["needs_look", "second", "Look again", null]);
    await close(tab);
    await key(tab, "1");
    await form(tab, "Record decision");
    assert.equal((await readFields(tab))[1], "first");
    await submit(tab, {inspected: true});
    assert.equal(sent[0].args.winner_id, "first");
    assert.equal(sent[0].args.note, "Look again");
    await key(tab, "K", 10);
    await form(tab, "Adopt suggestion");
    assert.deepEqual(await readFields(tab), [null, "second", null, "sug-4"]);
    await submit(tab, {inspected: true});
    assert.equal(sent.length, 2);
    assert.deepEqual(sent[1].args, {...fence, items: [entry], suggestion_id: "sug-4"});
    assert.deepEqual(tab.problems, []);
  });
}

test("typing, composition, repeats and a read-only desktop cannot open decisions", {skip}, async t => {
  const {tab, sent} = await card(t);
  const open = await tab.run(() => {
    const input = document.body.appendChild(document.createElement("input"));
    input.focus();
    const press = (node, options) => node.dispatchEvent(new KeyboardEvent("keydown", {key: "k", bubbles: true, ...options}));
    press(input);
    input.remove();
    for (const options of [{repeat: true}, {isComposing: true}, {altKey: true}]) press(document.body, options);
    return Boolean(document.querySelector("dialog[open]"));
  });
  assert.equal(open, false);
  assert.equal(sent.length, 0);
  const locked = await openPage(t, "media", "host", {readOnly: true, actions: []});
  await locked.tab.until("locked card", () => document.querySelector(".card"));
  await key(locked.tab, "f");
  assert.equal(await locked.tab.run(() => Boolean(document.querySelector(".review-actions, dialog[open]"))), false);
  assert.equal(locked.sent.length, 0);
});

async function interrupt(tab) {
  await tab.run(() => {
    const fetch = window.fetch;
    window.requests = [];
    window.fetch = (path, options) => {
      if (path === "/v1/commands/media_decide") {
        window.requests.push(JSON.parse(options.body));
        return Promise.reject(new TypeError("connection closed"));
      }
      if (path.startsWith("/v1/commands/")) {
        window.requests.push(path);
        return Response.json(window.receipt ?? {}, {status: window.statusCode ?? 502});
      }
      if (window.deleted && path.startsWith("/v1/queries/media_round_header?")) {
        window.requests.push("missing round");
        return Response.json({error: {code: "NOT_FOUND"}}, {status: 404});
      }
      return fetch(path, options);
    };
  });
  await key(tab, "2");
  await form(tab, "Record decision");
  await writeDraft(tab, "Remember this");
  await fill(tab, {inspected: true});
  await tab.until("pending response", () => document.querySelector("dialog [role=alert]")?.textContent.includes("Decision pending"));
  await close(tab);
}

test("an expired receipt keeps owner text without a second send", {skip}, async t => {
  const {tab} = await card(t);
  await interrupt(tab);
  await tab.run(() => {
    window.statusCode = 410;
    window.receipt = {error: {code: "COMMAND_RESULT_EXPIRED"}, reconciliation: {
      command_id: window.requests[0].command_id, method: "media_decide", outcome: "expired", definitive: false}};
  });
  await press(tab, "Check receipt");
  await tab.until("received", () => document.body.innerText.includes("receipt expired"));
  await key(tab, "f");
  await form(tab, "Record decision");
  assert.deepEqual(await readFields(tab), ["needs_look", "second", "Remember this", null]);
  const [post, get] = await tab.run(() => window.requests);
  assert.equal(get, "/v1/commands/" + post.command_id + "?project_id=" + project);
  assert.equal(await tab.run(() => window.requests.filter(row => typeof row === "object").length), 1);
});

test("live round removal waits for authoritative command absence", {skip}, async t => {
  const {tab} = await card(t);
  await interrupt(tab);
  await tab.run(project => {
    window.deleted = true;
    window.statusCode = 404;
    window.receipt = {error: {code: "NOT_FOUND"}, reconciliation: {outcome: "unavailable", stop_condition: {reason: "not_found"}}};
    window.dispatchEvent(new CustomEvent("checklistChange", {detail: {project}}));
  }, project);
  await tab.until("deleted", () => document.body.innerText.includes("round was deleted"));
  const [post, missing, get] = await tab.run(() => window.requests);
  assert.equal(missing, "missing round");
  assert.equal(get, "/v1/commands/" + post.command_id + "?project_id=" + project);
});

test("Keep all shows the recommendation and its inspected originals before adoption", {skip}, async t => {
  const {tab, sent, media} = await card(t);
  media.list[0].disposition = "pending";
  await press(tab, "Manage rounds");
  await press(tab, "Keep all recommendations");
  await form(tab, "Confirm recommendations");
  const preview = await tab.run(() => document.querySelector("dialog form").innerText);
  assert.match(preview, /Keep 1 recommendation/);
  assert.match(preview, /accepted · second · Choose the second/);
  assert.equal(sent.length, 0);
  await fill(tab, {inspected: true});
  await tab.until("receipt", () => document.querySelector("dialog pre")?.textContent.includes("Recorded"));
  assert.deepEqual(sent[0].args, {...fence, items: [entry], suggestion_id: "sug-4"});
});

async function receipts(tab, mode, operation_id) {
  await press(tab, "Manage rounds");
  await press(tab, "Group receipts");
  await form(tab, "Group receipts");
  await fill(tab, {mode, operation_id});
}

test("an interrupted group can resume, show failure and retry with a new command reservation", {skip}, async t => {
  const {tab, sent, media} = await card(t);
  const original = operation({...fence, items: [{...entry, winner_id: "second"}], disposition: "accepted"});
  media.values.media_bulk_get = original;
  const nextID = crypto.randomUUID(), nextReservation = crypto.randomUUID();
  media.command = (name, args) => {
    if (name === "media_bulk_prepare") {
      const {supersedes_operation_id, ...intent} = args;
      const next = {...operation(intent), id: nextID, supersedes_operation_id};
      next.chunk_results[0].command_id = nextReservation;
      return media.values.media_bulk_get = next;
    }
    if (name !== "media_bulk_apply") return null;
    const part = media.values.media_bulk_get.chunk_results[0];
    part.state = args.operation_id === original.id ? "failed" : "committed";
    part.receipt = {state: part.state, operation_id: args.operation_id, id: part.id, round_id: "r-1",
      command_id: part.command_id, selected_item_ids: ["i-1"]};
    return {chunk: part.receipt};
  };
  await receipts(tab, "resume", original.id);
  await form(tab, "Send remaining parts");
  await fill(tab, {});
  await tab.until("failure", () => document.querySelector("dialog pre")?.innerText.includes("failed"));
  await close(tab);
  await receipts(tab, "retry", original.id);
  await form(tab, "Retry failed decisions");
  assert.equal(await tab.run(() => document.querySelector("dialog select").value), "second");
  await submit(tab, {inspected: true});
  assert.equal(sent.length, 3);
  assert.equal(sent[0].command_id, reserved);
  assert.equal(sent[1].args.supersedes_operation_id, original.id);
  assert.equal(sent[2].command_id, nextReservation);
  assert.equal(sent[2].args.operation_id, nextID);
  assert.deepEqual(tab.problems, []);
});

test("Closer look shares owner edits with the card and an edited recommendation becomes an owner decision", {skip}, async t => {
  const {tab, sent} = await card(t);
  await press(tab, "Closer look…");
  await tab.until("inspector Pick", selector => {
    const button = document.querySelector("dialog.inspector " + selector);
    button?.click();
    return Boolean(button);
  }, picked);
  await tab.until("nested decision", () => document.querySelector("dialog.owner-dialog textarea"));
  await writeDraft(tab, "Use the revised take");
  await tab.run(() => document.querySelector("dialog.owner-dialog").close());
  await tab.until("back to inspector", () => !document.querySelector("dialog.owner-dialog"));
  await close(tab);
  await key(tab, "k");
  await form(tab, "Record decision");
  assert.deepEqual(await readFields(tab), ["accepted", "second", "Use the revised take", null]);
  await submit(tab, {inspected: true});
  assert.ok(sent[0].url.endsWith("/media_decide"));
  assert.equal(sent[0].args.note, "Use the revised take");
});

test("an unchanged suggested Pick adopts the exact suggestion and C, L, S and N open the matching controls", {skip}, async t => {
  const {tab, sent, media} = await card(t);
  await key(tab, "2");
  await form(tab, "Record decision");
  await submit(tab, {inspected: true});
  assert.ok(sent[0].url.endsWith("/media_adopt_suggestion"));
  assert.equal(sent[0].args.suggestion_id, "sug-4");
  media.item.agent_suggestions.push({id: "other", disposition: "needs_look", note: "Check light"});
  await key(tab, "s");
  await form(tab, "Adopt suggestion");
  assert.equal((await readFields(tab))[3], "other");
  await close(tab);
  for (const [shortcut, decision] of [["c", "changes_requested"], ["l", "needs_look"], ["n", ""], ["a", "accepted"]]) {
    await key(tab, shortcut);
    await form(tab, "Record decision");
    assert.equal((await readFields(tab))[0], decision);
    if (shortcut === "n") assert.equal(await tab.run(() => document.activeElement.name), "note");
    await close(tab);
  }
  assert.equal(sent.length, 1);
});

test("only a current flag can be dismissed, and the withdrawal names the exact current decision", {skip}, async t => {
  const {tab, sent, media} = await card(t);
  await press(tab, "Decide selected item");
  await press(tab, "Dismiss suggestion");
  await fill(tab, {suggestion_id: "sug-4"});
  await tab.until("accept is not a flag", () => document.querySelector("dialog [role=alert]")?.textContent.includes("review changed"));
  assert.equal(sent.length, 0);
  media.item.agent_suggestions[0].disposition = "needs_look";
  await submit(tab, {});
  assert.deepEqual(sent[0].args, {round_id: "r-1", suggestion_id: "sug-4"});
  Object.assign(media.item, {disposition: "accepted", decision: {id: "d1"}, last_decision_id: "d1"});
  await press(tab, "Decide selected item");
  await press(tab, "Withdraw decision");
  await submit(tab, {});
  assert.deepEqual(sent[1].args, {...fence, items: [{item_id: "i-1", expected_revision: 1, decision_id: "d1"}]});
});
