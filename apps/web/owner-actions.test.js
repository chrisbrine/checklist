import assert from "node:assert/strict";
import {afterEach, test} from "node:test";
import {createHost, useHost} from "./host.js";
import {OwnerActions, ownerAllowed, ownerEndpoint} from "./owner-actions.js";
import {createWithFiles} from "./owner-capture.js";
import {upload} from "./owner-uploads.js";
import {projectSelector} from "./routes.js";
import {OwnerWrites} from "./write-view.js";
import {loadWebCore} from "./testing/web-core.js";

const {core, skip} = await loadWebCore();
const project = "alpha";
const uploadId = "11111111-2222-4333-8444-555555555555";
const path = "/v1/projects/" + projectSelector(project) + "/uploads";
const put = path.replace("/projects/", "/web/projects/") + "/" + uploadId;
afterEach(() => useHost(null));

function fixture(reply) {
  const app = {state: {projects: [{id: project, writable_actions: ["*"]}]}, session: {csrfToken: "A".repeat(43)},
    core, run: (lane, work) => lane.run(work)};
  app.writes = new OwnerWrites(app);
  useHost(Object.assign(createHost(), {fetch: reply}));
  return new OwnerActions(app, "test");
}

function ok(body, result = {}) {
  return Response.json({status: "succeeded", proof_kind: "browser_authelia_session", command_id: body.command_id, result});
}

test("full owner checks apply to both transports and exclude a different project or read-only view", () => {
  const {app} = fixture();
  assert.equal(ownerAllowed(app, project), true);
  assert.equal(ownerAllowed(app, "beta"), false);
  const empty = {...app, state: {projects: []}};
  assert.equal(ownerAllowed(empty), false);
  for (const chrome of ["host", "app"]) {
    useHost({capabilities: {chrome, actions: ["*"]}});
    assert.equal(ownerAllowed(empty), false);
    assert.equal(ownerAllowed(app, project), chrome === "app");
  }
  useHost({capabilities: {chrome: "app", actions: []}});
  assert.equal(ownerAllowed(app, project), false);
});

test("unconfirmed commands and HTTP changes retry the original body once", {skip}, async () => {
  for (const [method, params] of [["project_create", null], ["enroll_owner", {}]]) {
    const sent = [];
    const work = fixture((path, init) => {
      sent.push([path, init.body]);
      assert.equal(init.headers["X-Checklist-CSRF"], "A".repeat(43));
      if (sent.length === 1) throw new Error("offline");
      return ok(JSON.parse(init.body), {id: "new"});
    });
    await assert.rejects(work.send(method, null, {name: "one"}, params));
    assert.equal(work.locked, true);
    await work.send(method, null, {name: "changed"}, params);
    assert.deepEqual(sent[0], sent[1]);
    assert.equal(JSON.parse(sent[0][1]).project_id, undefined);
    work.close();
    assert.equal(work.app.writes.forms.size, 0);
  }
});

test("issuer and scoped grant paths bind selectors, reject invalid identifiers", () => {
  const route = ownerEndpoint("revoke_grant", project, {issuer_id: "box"});
  assert.equal(route.path, "/v1/auth/project-grants/" + projectSelector(project) + "/box/revoke");
  for (const id of ["..", "a/b", "a#b", "a?b", ""]) assert.throws(() => ownerEndpoint("revoke_issuer", null, {id}));
});

test("staging verifies the file and retries the commit without repeating its PUT", {skip}, async () => {
  const sent = [];
  let reserved;
  const work = fixture((url, init) => {
    sent.push(url);
    if (url === put) {
      assert.equal(init.headers["X-Checklist-Upload-Token"], "one-shot");
      return Response.json({data: {uploaded: true, bytes: 3}});
    }
    const body = JSON.parse(init.body);
    if (url === path) {
      reserved = {...body.args, upload_id: uploadId, object_id: "object", object_version: 1};
      return ok(body, {...reserved, transfer: {path: put, method: "PUT", upload_token: "one-shot"}});
    }
    if (sent.length === 3) throw new Error("unconfirmed");
    return ok(body, {...reserved, state: "published"});
  });
  const file = new File(["abc"], "image.png");
  await assert.rejects(upload(work, project, file));
  const saved = await upload(work, project, file);
  assert.equal(saved.result.object_id, "object");
  const commit = path + "/" + uploadId + "/commit";
  assert.deepEqual(sent, [path, put, commit, commit]);
});

test("queries are scoped GETs and do not write", async () => {
  const work = fixture((path, init) => {
    assert.equal(init.method, "GET");
    assert.equal(path, "/v1/queries/diagnostics_summary?project_id=alpha");
    return Response.json({data: {healthy: true}});
  });
  assert.deepEqual(await work.readOwner("diagnostics_summary", {project_id: project}), {healthy: true});
});

test("an ambiguous media decision reuses the original review basis on retry", {skip}, async () => {
  const sent = [];
  const work = fixture((url, init) => {
    sent.push(url);
    if (init.method === "GET") return Response.json({data: {revision: sent.length}});
    if (sent.length === 2) throw new Error("interrupted");
    return ok(JSON.parse(init.body), {project_id: project});
  });
  const decide = async () => {
    const row = await work.readOwner("media_round_header", {project_id: project, round_id: "r"});
    return work.send("media_decide", project, {expected_revision: row.revision});
  };
  await assert.rejects(decide());
  await decide();
  assert.equal(sent.length, 3);
  assert.equal(sent[1], sent[2]);
});

test("a failed PUT reissues only the grant and ticket attachment consumes the reservation", {skip}, async () => {
  const sent = [];
  const transfer = {path: put, method: "PUT", upload_token: "first"};
  const work = fixture((url, init) => {
    sent.push(url);
    if (url === put) {
      if (init.headers["X-Checklist-Upload-Token"] === "first") throw new Error("offline");
      return Response.json({data: {uploaded: true, bytes: 3}});
    }
    const body = JSON.parse(init.body);
    if (url === path) return ok(body, {...body.args, transfer, upload_id: uploadId, object_version: 1});
    if (url.endsWith("/reissue")) {
      assert.notEqual(body.command_id, body.args.reservation_command_id);
      assert.equal(body.args.reservation_command_id, work.completed.get("upload_reserve").command_id);
      return Response.json({data: {transfer: {...transfer, upload_token: "second"}}});
    }
    assert.equal(body.args.staged_upload, uploadId);
    assert.equal(body.args.expected_revision, 4);
    return ok(body, {attachment_id: "linked"});
  });
  const attach = () => upload(work, project, new File(["abc"], "draft.txt"), "ticket", {expected_revision: 4});
  await assert.rejects(attach());
  assert.equal((await attach()).result.attachment_id, "linked");
  assert.deepEqual(sent, [path, put, path + "/" + uploadId + "/reissue", put, "/v1/commands/attachment_add"]);
});

test("closing a form or losing its project fences later stages", async () => {
  const work = fixture(() => assert.fail("closed work must never write"));
  work.app.state.projects = [];
  await assert.rejects(work.send("task_edit", project, {}), /read-only/);
  work.close();
  await assert.rejects(work.send("project_create", null, {}), /read-only/);
});

test("quick capture retries one unconfirmed attachment without repeating the ticket or earlier uploads", {skip}, async () => {
  const requests = [], linked = [], puts = [];
  const work = fixture((url, init) => {
    requests.push(url);
    if (url === put) {
      puts.push(init.body.name);
      return Response.json({data: {uploaded: true, bytes: init.body.size}});
    }
    const body = JSON.parse(init.body);
    if (url === path) return ok(body, {...body.args, upload_id: uploadId, transfer: {method: "PUT", path: put, upload_token: "grant"}});
    if (url.endsWith("task_create")) return ok(body, {id: "created", revision: 1});
    linked.push(body);
    if (linked.length === 2) throw new Error("lost receipt");
    return ok(body, {attachment_id: "ready"});
  });
  const files = ["first", "second"].map(name => new File([name], name));
  const run = () => createWithFiles(work, {title: "Capture", status: "queue"}, project, files);
  await assert.rejects(run(), /Ticket created.*second/);
  await run();
  assert.deepEqual(puts, ["first", "second"]);
  assert.equal(requests.filter(url => url.endsWith("task_create")).length, 1);
  assert.notEqual(linked[0].command_id, linked[1].command_id);
  assert.deepEqual(linked[1], linked[2]);
  work.close();
  assert.equal(work.app.writes.forms.size, 0);
});

test("portable export uses the scoped HTTP write and excludes arbitrary backup subpaths", {skip}, async () => {
  const backup_id = "22222222-3333-4444-8555-666666666666";
  const work = fixture((url, init) => {
    assert.equal(url, "/v1/backups/" + backup_id + "/export");
    const body = JSON.parse(init.body);
    assert.equal(body.project_id, project);
    assert.deepEqual(body.args, {format_version: 1});
    return ok(body, {export_id: "ready"});
  });
  const receipt = await work.send("backup_export", project, {format_version: 1}, {backup_id});
  assert.equal(receipt.result.export_id, "ready");
  assert.throws(() => createHost().httpWrite({path: "/v1/backups/" + backup_id + "/restore", csrf: "A".repeat(43)}));
});

test("reissue uses the server reservation even when the adapter receipt has a different ID", async () => {
  const reservation_command_id = crypto.randomUUID();
  const transfer = {path: put, method: "PUT", upload_token: "replacement"};
  const work = fixture((url, init) => {
    assert.equal(url, path + "/" + uploadId + "/reissue");
    const body = JSON.parse(init.body);
    assert.notEqual(body.command_id, reservation_command_id);
    assert.equal(body.args.reservation_command_id, reservation_command_id);
    return Response.json({data: {transfer}});
  });
  const upload = {upload_id: uploadId, object_version: 1, sha256: "b".repeat(64), reservation_command_id};
  work.completed.set("upload_reserve", {command_id: crypto.randomUUID(), result: upload});
  assert.deepEqual(await work.reissue(project, upload), transfer);
  await assert.rejects(work.reissue(project, {...upload, upload_id: "different"}), /changed/);
});
