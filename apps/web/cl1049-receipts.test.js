import assert from "node:assert/strict";
import {test} from "node:test";
import {createHost, useHost} from "./host.js";
import {editChoice, followDecisions, mediaState, omission, reconcileDecision, sendDecision} from "./owner-media-desk.js";
import {readRound} from "./owner-media-snapshot.js";
import {entry, fence, header, mediaFixture, project, row} from "./testing/owner-media-fixture.js";

const method = "media_decide";
const absent = {error: {code: "NOT_FOUND"}, reconciliation: {outcome: "unavailable", definitive: false,
  stop_condition: {reason: "not_found"}}};
const gone = {error: {code: "COMMAND_RESULT_EXPIRED"}, reconciliation: {outcome: "expired", definitive: false}};
const args = {...fence, items: [entry], disposition: "accepted", winner_id: "first", note: "Original"};
const reply = (body, status = 200) => Response.json(body, {status});

function setup(t) {
  const media = mediaFixture(), events = [], writes = [];
  const app = {
    state: {projects: [{id: project, writable_actions: ["*"]}]}, session: {},
    run: (_, run) => run(new AbortController().signal),
    main: {load: mode => events.push("main " + mode)}, detail: {view: {}, load: mode => events.push("detail " + mode)},
    owner: {badge: () => events.push("badge")},
  };
  const work = {app, canSend: () => true};
  const state = mediaState(app, row);
  editChoice(state, "note", " Original ");
  editChoice(state, "winner_id", "first");
  const server = useHost(Object.assign(createHost(), {
    ownerQuery(name) {
      events.push(name);
      const data = media.readOwner(name);
      return data ? reply({data}) : reply({error: {code: "NOT_FOUND"}}, 404);
    },
    fetch(path) {
      events.push(path);
      return reply(absent, 404);
    },
    write({method, projectId, commandId, args}) {
      writes.push({method, projectId, commandId, args});
      throw new Error("connection closed");
    },
    decodeReceipt: () => ({status: "succeeded"}),
  }));
  t.after(() => useHost(null));
  const send = () => sendDecision(work, {item: media.item}, method, args);
  return {media, work, app, state, server, events, writes, send};
}

test("the desk shares one pending command, checks scope and retries the unchanged signed fields only", async t => {
  const {app, state, server, events, writes, send} = setup(t);
  await assert.rejects(send(), /pending/);
  await assert.rejects(send(), /pending/);
  assert.equal(omission(app, {...row}), "Decision pending");
  assert.equal(omission(app, {...row, project_id: "other"}), "");
  assert.equal(omission(app, {...row, round_id: "other"}), "");
  assert.equal(writes.length, 1);
  await reconcileDecision(app, state);
  assert.equal(state.retry, true);
  const path = "/v1/commands/" + writes[0].commandId + "?project_id=" + project;
  assert.deepEqual(events, ["media_round_header", "media_item_get", path]);
  editChoice(state, "note", "Newer note");
  editChoice(state, "winner_id", "second");
  server.write = ({method, projectId, commandId, args}) => {
    writes.push({method, projectId, commandId, args});
    return reply({});
  };
  await reconcileDecision(app, state, true);
  assert.deepEqual(writes, [writes[0], writes[0]]);
  assert.deepEqual(writes[0].args, args);
  assert.equal(state.sent, null);
  assert.deepEqual(state.draft, {note: "Newer note", winner_id: "second"});
  assert.equal(omission(app, row), "Unsent draft");
  assert.deepEqual(events.slice(-3), ["main passive", "badge", "detail passive"]);
  await assert.rejects(send(), /Close this form/);
  assert.equal(writes.length, 2);
});

test("missing round requires a second authoritative absence, in order, even on a live update", async t => {
  const {media, app, state, server, events, writes, send} = setup(t);
  await assert.rejects(send(), /pending/);
  media.values.media_round_header = null;
  const fetch = server.fetch;
  const untrusted = [reply({}, 404), new Response("missing", {status: 404}), reply(absent, 502),
    reply({...absent, command_id: "another"}, 404), reply({...gone, reconciliation: {...gone.reconciliation, project_id: "another"}}, 410)];
  for (const response of untrusted) {
    server.fetch = () => response;
    await reconcileDecision(app, state, true);
    assert.ok(state.sent);
    assert.equal(state.retry, false);
  }
  events.length = 0;
  server.fetch = fetch;
  followDecisions(app, "other");
  assert.deepEqual(events, []);
  followDecisions(app, project);
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(events.slice(0, 2), ["media_round_header", "/v1/commands/" + writes[0].commandId + "?project_id=" + project]);
  assert.equal(state.sent, null);
  assert.match(state.message, /round was deleted.*did not receive/);
  assert.equal(writes.length, 1);
});

test("a retry rechecks the current revision and releases only after authenticated absence", async t => {
  const {media, app, state, server, writes, send} = setup(t);
  await assert.rejects(send(), /pending/);
  await reconcileDecision(app, state);
  assert.ok(state.retry);
  media.item.revision++;
  const fetch = server.fetch;
  server.fetch = () => reply({error: {code: "NOT_FOUND"}}, 404);
  await reconcileDecision(app, state, true);
  assert.ok(state.sent);
  server.fetch = fetch;
  await reconcileDecision(app, state, true);
  assert.equal(state.sent, null);
  assert.match(state.message, /changed.*never arrived/);
  assert.equal(writes.length, 1);
});

test("a scoped expired receipt preserves the note and pick and cannot be sent again from the same form", async t => {
  const {app, state, server, writes, send} = setup(t);
  await assert.rejects(send(), /pending/);
  const command_id = writes[0].commandId;
  server.fetch = () => reply({...gone, reconciliation: {...gone.reconciliation, method, command_id, project_id: project}}, 410);
  await reconcileDecision(app, state, true);
  await reconcileDecision(app, state, true);
  await assert.rejects(send(), /received.*expired/);
  assert.equal(state.sent, null);
  assert.deepEqual(state.draft, {note: " Original ", winner_id: "first"});
  assert.equal(writes.length, 1);
});

test("a terminal receipt clears only matching drafts, and grants are rechecked after the read", async t => {
  const {app, state, server, send} = setup(t);
  await assert.rejects(send(), /pending/);
  const command_id = state.sent.commandId;
  const response = () => reply({command_id, command_outcome: "succeeded", reconciliation: {
    command_id, method, project_id: project, definitive: true, outcome: "applied"}});
  const [owner] = app.state.projects;
  server.fetch = () => { app.state.projects = []; return response(); };
  await reconcileDecision(app, state);
  assert.ok(state.sent);
  app.state.projects = [owner];
  server.fetch = response;
  await reconcileDecision(app, state);
  assert.deepEqual(state.draft, {});
  assert.match(state.message, /recorded/);
});

test("distinct explanations for a closed round and a replacement manifest at read and send", async t => {
  const {work, server, media} = setup(t);
  for (const [code, patch, message] of [
    ["MEDIA_ROUND_CLOSED", {state: "closed"}, /round is closed/],
    ["MEDIA_MANIFEST_CHANGED", {manifest: {id: "different"}}, /published items changed/],
  ]) {
    const readOwner = () => ({...header, ...patch});
    await assert.rejects(readRound({readOwner}, header, project), message);
    server.write = () => reply({error: {code}}, 409);
    await assert.rejects(sendDecision({...work}, {item: media.item}, method, args), message);
  }
});

test("a live change never releases a sending decision and a late retry refusal checks both reads again", async t => {
  const {app, state, server, media, events, send} = setup(t);
  const gate = Promise.withResolvers();
  server.write = () => gate.promise;
  const sending = send();
  assert.ok(state.busy);
  followDecisions(app, project);
  await reconcileDecision(app, state, true);
  assert.deepEqual(events, []);
  gate.reject(new Error("lost reply"));
  await assert.rejects(sending, /pending/);
  server.write = () => {
    media.round.revision++;
    return reply({error: {code: "MEDIA_ROUND_CLOSED"}}, 409);
  };
  await reconcileDecision(app, state, true);
  assert.equal(state.sent, null);
  assert.match(state.message, /never arrived/);
  assert.equal(events.filter(name => name === "media_round_header").length, 2);
  assert.equal(events.filter(name => name.startsWith("/v1/commands/")).length, 2);
});
