import assert from "node:assert/strict";
import {test} from "node:test";
import {roundForms} from "./owner-media-actions.js";
import {fileIntake} from "./owner-media-files.js";
import {fill, openPage, press, skip, submit} from "./testing/owner-browser.js";
import {entry, fence, header, project, row} from "./testing/owner-media-fixture.js";

const fields = [{id: "character", label: "Character", required: true}, {id: "motion", label: "Movement"}];
const round = {...header, task: {id: "ticket"}, type_revision: {schema: {fields}}, state: "draft"};
const selected = ["Fox_walk.png", "Owl-fly.png"].map(name => ({
  name, object_id: crypto.randomUUID(), sha256: "a".repeat(64), size: 100,
}));

function expected(ids) {
  return {round_id: round.id, sources: [
    {object_id: ids[0], columns: {title: "Fox_walk", field0: "Fox", field1: "walk"}},
    {object_id: ids[1], columns: {title: "New title", field0: "Owl", field1: "soar"}},
  ], mapping: {input: "selected_files", assignments: fields.map(({id}, i) => ({
    field_id: id, source: {kind: "column", column_id: "field" + i},
  }))}};
}

function native(t, files) {
  const requests = [], sent = [];
  t.after(() => { Reflect.deleteProperty(globalThis, "window"); });
  globalThis.window = {__checklistHost: {version: 1, capabilities: ["media_intake_files"],
    request(kind, args) {
      requests.push({kind, args});
      return {files};
    }}};
  const work = {
    readFresh: () => structuredClone(round), readOwner: () => structuredClone(round),
    send: (method, project, args) => sent.push({method, project, args}),
  };
  const next = () => fileIntake({name: "round_id"}).next(work, {round_id: round.id}, project);
  return {work, requests, sent, next};
}

test("the Finder adapter receives only the round scope and maps edited filename tokens per published object", async t => {
  const {work, requests, sent, next} = native(t, selected);
  const preview = await next();
  assert.deepEqual(requests, [{kind: "media_intake_files", args: {project_id: project, round_id: round.id, task_id: "ticket"}}]);
  const values = Object.fromEntries(preview.fields.map(field => [field.name, field.value]));
  assert.deepEqual(values, {"title:0": "Fox_walk", "0:0": "Fox", "0:1": "walk", "title:1": "Owl-fly", "1:0": "Owl", "1:1": "fly"});
  await preview.run(work, {...values, "title:1": "New title", "1:1": "soar"});
  assert.deepEqual(sent, [{method: "media_intake_preview", project, args: expected(selected.map(file => file.object_id))}]);
  work.readFresh = () => ({...round, revision: 2});
  await assert.rejects(preview.run(work, values), /review changed/);
  assert.equal(sent.length, 1);
});

test("no path, invalid object, missing hash or oversized picker result reaches preview", async t => {
  const files = [{}];
  const {next, sent} = native(t, files);
  for (const patch of [{name: "/folder/file.png"}, {name: "folder\\file.png"}, {object_id: "bad"}, {sha256: ""}, {size: 2 ** 31}]) {
    files[0] = {...selected[0], ...patch};
    await assert.rejects(next());
  }
  assert.deepEqual(sent, []);
});

test("the available round controls follow server state and receipts remain readable", () => {
  const available = state => roundForms(project, {...header, state}).map(form => form.method);
  for (const state of ["draft", "open", "closed", "canceled", "archived"]) {
    const controls = available(state);
    assert.equal(controls.includes("media_round_finish"), state === "open");
    assert.equal(controls.includes("media_round_delete"), ["closed", "canceled", "archived"].includes(state));
    assert.equal(controls.includes("media_round_archive"), ["closed", "canceled"].includes(state));
    assert.equal(controls.includes("media_round_successor"), ["open", "closed"].includes(state));
    assert.equal(controls.includes("media_round_send_result"), ["draft", "open"].includes(state));
    assert.equal(controls.includes("media_round_publish"), ["draft", "open"].includes(state));
    assert.ok(controls.includes("media_round_deletion_get"));
    assert.ok(controls.includes("media_round_page"));
  }
});

const ready = (tab, name) => tab.until(name, label => {
  const form = document.querySelector("dialog form");
  return form?.getAttribute("aria-label") === label && !form.querySelector("fieldset").disabled;
}, name);

test("Chromium uploads both selected files and submits only the edited columns and confirmed object IDs", {skip}, async t => {
  const {tab, media, sent} = await openPage(t, "media");
  Object.assign(media.round, round);
  const ids = selected.map(file => file.object_id);
  await tab.run(ids => {
    // Assign a different published object ID to each reservation in the owner test service.
    const fetch = window.fetch;
    let current;
    window.fetch = async (path, options) => {
      const response = await fetch(path, options);
      if (options?.method !== "POST" || !path.includes("/uploads")) return response;
      const receipt = await response.json();
      if (path.endsWith("/uploads")) current = ids.shift();
      receipt.result.object_id = current;
      return Response.json(receipt);
    };
  }, ids);
  await press(tab, "Types and intake");
  await press(tab, "Choose media files");
  await ready(tab, "Choose media files");
  assert.ok(await tab.run(names => {
    const input = document.querySelector("dialog input[type=file]");
    const items = new DataTransfer();
    for (const name of names) items.items.add(new File([name], name, {type: "image/png"}));
    input.files = items.files;
    input.dispatchEvent(new Event("change", {bubbles: true}));
    return input.multiple;
  }, selected.map(file => file.name)));
  await fill(tab, {round_id: round.id});
  await ready(tab, "Preview selected files");
  await fill(tab, {"title:1": "New title", "1:1": "soar"});
  await tab.until("intake preview", () => document.querySelector("dialog .owner-result"));
  assert.equal(sent.length, 7);
  assert.deepEqual(sent.filter(cmd => cmd.method === "PUT").map(cmd => cmd.bytes), selected.map(file => file.name.length));
  assert.ok(sent.filter(cmd => cmd.url.endsWith("/uploads")).every(cmd => cmd.args.kind === "media" && cmd.args.task_id === "ticket"));
  assert.deepEqual(sent.at(-1).args, expected(ids));
  assert.deepEqual(tab.problems, []);
});

test("Chromium edits the selected item at its read revision and finishes the round on its exact manifest", {skip}, async t => {
  const {tab, sent} = await openPage(t, "media", "app");
  await press(tab, "Decide selected item");
  await press(tab, "Edit item");
  await ready(tab, "Save item");
  await submit(tab, {title: "New title", metadata: JSON.stringify({subject: "Fox"})});
  assert.ok(sent[0].url.endsWith("/media_item_update"));
  assert.deepEqual(sent[0].args, {item_id: row.id, expected_revision: entry.expected_revision, title: "New title", metadata: {subject: "Fox"}});
  await press(tab, "Manage rounds");
  await press(tab, "Finish round");
  await ready(tab, "Finish round");
  await submit(tab, {});
  assert.ok(sent[1].url.endsWith("/media_round_finish"));
  assert.deepEqual(sent[1].args, fence);
});
