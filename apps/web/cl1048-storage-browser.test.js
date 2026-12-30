import assert from "node:assert/strict";
import {test} from "node:test";
import {backup, fill, openPage, press, project, skip} from "./testing/owner-browser.js";
import {projectSelector} from "./routes.js";

const {backup_id, manifest_sha256} = backup;
const hash = "b".repeat(64);
const projectRoute = "/v1/projects/" + projectSelector(project);
const projectSettings = {id: project, revision: 8, settings_revision: 5,
  policy: {agent_rule_changes: "owner_only"},
  archive_storage: {preset: "keep_originals", large_original_bytes: 200, retained_budget_bytes: 100},
  ticket_cleanup: {closed_days: 90, closed_purge_enabled: false, done_evidence_enabled: false}};
const task_id = "ticket-one";
const job = {project_id: project, task_id, id: "job-1", state: "failed", revision: 7, kind: "archive_cleanup",
  can_cancel_remaining: true, can_retry: true, last_error_code: "BACKUP_IO_ERROR"};
const historical = {backup_id: "historical", state: "complete", prune: false, upgrade_protection: "historical",
  keep_reasons: ["protected_upgrade", "owner_pinned"]};
const newest = {backup_id, state: "complete", prune: false, keep_reasons: ["newest"]};
const preview = {backup_id, manifest_sha256, state: "complete", verified_at: "2026-12-30",
  existing_store_preserved: true, authority: "new_incarnation_recovery_required", unavailable_count: 1};
const copy = {backup_id, manifest_sha256, status: "complete", existing_store_preserved: true,
  restore_id: "restored", store_incarnation: "new", dispatch: "quarantined"};
const storage = {latest: {backup_id, failure_code: "NOT_FOUND", state: "incomplete", project_id: project,
  task_id, request_id: "r", note_id: "owner-note"}, backup_missing_attachment_attention: {failure_id: backup_id},
  automatic_backup: {status: "unobserved"}, managed_bytes: 370, retained_bytes: 920};

function inventory(incomplete) {
  return {preview_sha256: hash, prune_count: 1, snapshot_count: 3, retained_count: 2, backup_keep_count: 1,
    snapshots: [newest, historical, {backup_id: "old", state: incomplete ? "incomplete" : "complete", prune: true, keep_reasons: []}],
    orphan_staging_directories: incomplete ? [{operation_id: "orphan", action: "kept", reason: "unrecorded"}] : []};
}

async function setup(t, chrome) {
  const {tab, sent, media} = await openPage(t, "tickets", chrome);
  const replies = {restore_preview: preview, restore_create: copy, backup_prune_preview: inventory(false),
    backup_incomplete_preview: inventory(true)};
  const queries = {storage_status: storage, backup_retention_get: {backup_keep_count: 4},
    cleanup_job_list: {cleanup_jobs: [job], total_count: 1}, cleanup_job_get: job,
    task_context: {project_id: project, task: {id: task_id, project_id: project, revision: 9, key: "T-1", archived: true}},
    ticket_cleanup_receipts: {receipts: [{id: "receipt-1", cause: "automatic", created_at: "Monday"}], has_more: false}};
  media.readOwner = name => queries[name];
  media.command = name => replies[name];
  await tab.run((path, settings) => {
    const fetchFromFixture = window.fetch;
    window.lookups = [];
    window.fetch = (url, init) => {
      if (!init?.method || init.method === "GET") lookups.push(url);
      if (url === path) return Promise.resolve(Response.json({data: settings}));
      return fetchFromFixture(url, init);
    };
  }, projectRoute + "/settings", projectSettings);
  return {tab, sent, replies, queries};
}

async function openStorage(tab, name) {
  await press(tab, "Settings");
  await press(tab, "Storage and backups");
  await press(tab, name);
}

async function shows(tab, part) {
  await tab.until(part, text => document.querySelector("dialog[open]")?.innerText.includes(text), part);
}

async function ready(tab, field) {
  await tab.until(field, name => Boolean(document.querySelector('dialog[open] [name="' + name + '"]:enabled')), field);
}

async function confirm(tab, label) {
  await press(tab, label);
  await press(tab, label);
}

const methods = sent => sent.map(item => item.url.split("/").at(-1));

test("L193 Chromium loads scoped failure links, reloads status and dismisses only the observed failure", {skip}, async t => {
  const {tab, sent} = await setup(t);
  await openStorage(tab, "Storage status");
  await shows(tab, "Backup failed");
  await shows(tab, "Affected ticket");
  await shows(tab, "Affected request");
  await shows(tab, "Affected note");
  await shows(tab, "unobserved");
  await press(tab, "Refresh status");
  await confirm(tab, "Dismiss backup failure");
  await shows(tab, "Warning dismissed");
  assert.deepEqual(methods(sent), ["backup_attention_dismiss"]);
  assert.equal(sent[0].project_id, undefined);
  assert.deepEqual(sent[0].args, {failure_id: backup_id});
  assert.deepEqual(tab.problems, []);
});

test("L193 Chromium withholds unrelated addresses and opens a scoped ticket from Storage", {skip}, async t => {
  const {tab, queries} = await setup(t);
  queries.storage_status = {...storage, latest: {...storage.latest, project_id: "foreign"}};
  await openStorage(tab, "Storage status");
  await shows(tab, "Backup failed");
  assert.equal(await tab.run(() => document.querySelector("dialog").innerText.includes("Affected")), false);
  queries.storage_status = storage;
  await press(tab, "Refresh status");
  await press(tab, "Affected ticket");
  await tab.until("ticket", () => document.querySelector("#detail select[aria-label=Priority]") !== null);
  assert.deepEqual(tab.problems, []);
});

test("L193 Chromium opens the affected note after loading its ticket history", {skip}, async t => {
  const {tab, sent} = await setup(t);
  await openStorage(tab, "Storage status");
  await press(tab, "Affected note");
  await tab.until("focused note", () => document.activeElement?.dataset.key === "note:owner-note");
  assert.equal(await tab.run(() => document.activeElement.innerText.includes("Owner-visible note")), true);
  assert.equal(sent.length, 0);
  assert.deepEqual(tab.problems, []);
});

test("L193 Chromium follows an affected request in Needs You with its exact scope", {skip}, async t => {
  const {tab, sent} = await setup(t);
  await openStorage(tab, "Storage status");
  await press(tab, "Affected request");
  await tab.until("request read", path => lookups.some(url => String(url).split("?")[0] === path), projectRoute + "/requests/r");
  assert.equal(sent.length, 0);
  assert.deepEqual(tab.problems, []);
});

test("L197 Chromium verifies the manifest again before requesting a quarantined restored copy", {skip}, async t => {
  const {tab, sent} = await setup(t, "app");
  await openStorage(tab, "Preview restore");
  await fill(tab, {backup_id});
  await shows(tab, "Restore rehearsal verified");
  await press(tab, "Prepare restored copy");
  await fill(tab, {hash});
  await shows(tab, "Enter the exact manifest");
  assert.equal(sent.length, 1);
  await fill(tab, {hash: manifest_sha256});
  await shows(tab, "Dispatch is quarantined");
  assert.deepEqual(methods(sent), ["restore_preview", "restore_create"]);
  assert.deepEqual(sent.map(r => r.args), [{backup_id}, {backup_id, manifest_sha256}]);
  assert.ok(sent.every(r => !r.project_id));
  assert.equal(await tab.run(path => lookups.filter(url => url === path).length, "/v1/backups/" + backup_id), 2);
  assert.deepEqual(tab.problems, []);
});

test("L197 Chromium blocks an inconsistent rehearsal and never reports an unfenced copy as ready", {skip}, async t => {
  const {tab, replies, sent} = await setup(t);
  replies.restore_preview = {...preview, manifest_sha256: hash};
  await openStorage(tab, "Preview restore");
  await fill(tab, {backup_id});
  await shows(tab, "did not match");
  assert.deepEqual(methods(sent), ["restore_preview"]);
  await press(tab, "Discard and close");
  replies.restore_preview = preview;
  replies.restore_create = {...copy, dispatch: "active"};
  await openStorage(tab, "Preview restore");
  await fill(tab, {backup_id});
  await press(tab, "Prepare restored copy");
  await fill(tab, {hash: manifest_sha256});
  await shows(tab, "Could not confirm a fenced copy");
  assert.equal(sent.length, 3);
});

async function plan(tab, incomplete = false) {
  const label = incomplete ? "Inspect incomplete backups" : "Retained backups and prune preview";
  await openStorage(tab, label);
  await press(tab, label);
  await shows(tab, "Preview only");
}

test("L199 Chromium pins a retained backup and binds prune to a fresh reviewed digest", {skip}, async t => {
  const {tab, sent} = await setup(t);
  await plan(tab);
  await confirm(tab, "Pin backup");
  await shows(tab, "Backup protection updated");
  assert.deepEqual(sent[1].args, {backup_id, pinned: true});
  await press(tab, "Close");
  await plan(tab);
  await confirm(tab, "Apply prune");
  await shows(tab, "Retirement result recorded");
  assert.deepEqual(methods(sent), ["backup_prune_preview", "backup_pin", "backup_prune_preview", "backup_prune"]);
  assert.deepEqual(sent[3].args, {preview_sha256: hash});
  assert.ok(sent.every(row => !row.project_id && row.csrf === "A".repeat(43)));
});

test("L199 Chromium refuses an inconsistent prune preview and never sends the destructive command", {skip}, async t => {
  const {tab, sent, replies} = await setup(t);
  replies.backup_prune_preview.prune_count = 2;
  const label = "Retained backups and prune preview";
  await openStorage(tab, label);
  await press(tab, label);
  await shows(tab, "No retirement is available");
  assert.deepEqual(methods(sent), ["backup_prune_preview"]);
});

test("L31 L199 Chromium reopens a completed durable plan by receipt with no repeat write", {skip}, async t => {
  const {tab, sent} = await setup(t);
  await tab.run(plan => {
    const fetchFromFixture = window.fetch;
    const command_id = "44444444-3333-4222-8111-000000000000";
    const last_change = {method: "backup_prune_preview", command_id, project_id: null};
    window.fetch = (url, init) => {
      if (url === "/v1/owner/workspace?surface=admission") return Promise.resolve(Response.json({data: {
        surface: "admission", write_admission: "writable", pending_count: 0, pending: [], last_change}}));
      if (url === "/v1/commands/" + command_id) return Promise.resolve(Response.json({
        command_id, command_outcome: "succeeded", data: plan, reconciliation: last_change}));
      return fetchFromFixture(url, init);
    };
  }, inventory(false));
  await press(tab, "Settings");
  await press(tab, "Recent changes");
  await press(tab, "backup prune preview · Installation · saved");
  await press(tab, "Review backup plan");
  await shows(tab, "Apply prune");
  assert.equal(sent.length, 0);
  await confirm(tab, "Apply prune");
  await shows(tab, "Retirement result recorded");
  assert.deepEqual(methods(sent), ["backup_prune"]);
  assert.deepEqual(sent[0].args, {preview_sha256: hash});
  assert.deepEqual(tab.problems, []);
});

test("L200 Chromium reviews orphan spools, retires historical protection separately and binds incomplete retirement", {skip}, async t => {
  const {tab, sent} = await setup(t, "app");
  await plan(tab, true);
  await shows(tab, "Unrecorded copies kept");
  await confirm(tab, "Retire historical protection");
  await shows(tab, "Backup protection updated");
  assert.deepEqual(sent[1].args, {backup_id: "historical", pinned: false, retire_upgrade_protection: true});
  await press(tab, "Close");
  await plan(tab, true);
  await confirm(tab, "Retire incomplete backups");
  await shows(tab, "Retirement result recorded");
  assert.deepEqual(methods(sent), ["backup_incomplete_preview", "backup_pin", "backup_incomplete_preview", "backup_incomplete_retire"]);
  assert.deepEqual(sent[3].args, {preview_sha256: hash});
});

test("L200 Chromium blocks an incomplete retirement preview selecting a completed backup", {skip}, async t => {
  const {tab, sent, replies} = await setup(t);
  replies.backup_incomplete_preview = inventory(false);
  await openStorage(tab, "Inspect incomplete backups");
  await press(tab, "Inspect incomplete backups");
  await shows(tab, "No retirement is available");
  assert.deepEqual(methods(sent), ["backup_incomplete_preview"]);
});

test("L201 L202 Chromium reloads scoped archive limits and preserves the ticket purge schedule on an evidence change", {skip}, async t => {
  const {tab, sent} = await setup(t);
  await openStorage(tab, "Archive storage");
  await ready(tab, "preset");
  await fill(tab, {preset: "clean_large_managed_on_archive", large_original_bytes: "500", retained_budget_bytes: "0"});
  await shows(tab, "Archive storage saved");
  await press(tab, "Reload");
  await ready(tab, "preset");
  await press(tab, "Close");
  await openStorage(tab, "Closed ticket cleanup");
  await ready(tab, "done_evidence_enabled");
  await fill(tab, {done_evidence_enabled: true});
  await shows(tab, "Cleanup schedule saved");
  assert.deepEqual(sent[0].args, {expected_revision: 8, settings_revision: 5,
    archive_storage: {preset: "clean_large_managed_on_archive", large_original_bytes: 500, retained_budget_bytes: 0}});
  assert.deepEqual(sent[1].args, {expected_revision: 8, policy: {agent_rule_changes: "owner_only"},
    ticket_cleanup: {closed_days: 90, closed_purge_enabled: false, done_evidence_enabled: true}});
  assert.deepEqual(methods(sent), ["archive_storage_settings", "project_settings_save"]);
  assert.ok(sent.every(item => item.project_id === project));
});

async function openJob(tab) {
  await openStorage(tab, "Ticket cleanup jobs");
  await fill(tab, {task_id});
  await press(tab, "archive_cleanup · failed · job-1");
}

test("L203 Chromium reloads a job before cancel, retry and undo archive, and can read the recorded result", {skip}, async t => {
  const {tab, sent, queries} = await setup(t);
  await openJob(tab);
  await shows(tab, "BACKUP_IO_ERROR");
  await press(tab, "Refresh job");
  await confirm(tab, "Cancel remaining cleanup");
  await shows(tab, "Cleanup updated");
  queries.cleanup_job_get = {...job, revision: 8};
  await press(tab, "Reload");
  await confirm(tab, "Retry cleanup");
  await shows(tab, "Cleanup updated");
  await press(tab, "Reload");
  await press(tab, "Undo archive");
  await press(tab, "Unarchive ticket");
  await tab.until("unarchive receipt", () => Boolean(document.querySelector("dialog pre")));
  assert.deepEqual(methods(sent), ["cleanup_job_cancel", "cleanup_job_retry", "task_archive"]);
  assert.deepEqual(sent.map(row => row.args), [{cleanup_job_id: job.id, expected_revision: 7}, {cleanup_job_id: job.id, expected_revision: 8},
    {task_id, action: "unarchive", expected_revision: 9}]);
  await press(tab, "Close");
  await openStorage(tab, "Cleanup receipts");
  await shows(tab, "Monday");
  queries.ticket_cleanup_receipts = {receipt: {id: "receipt-1"}, items: [{status: "completed"}]};
  await press(tab, "Monday · automatic · receipt-1");
  await shows(tab, "Results");
  assert.ok(await tab.run(() => lookups.includes("/v1/queries/ticket_cleanup_receipts?project_id=project-identity&receipt_id=receipt-1&section=items")));
  assert.deepEqual(tab.problems, []);
});

test("L203 Chromium rejects a cleanup detail carrying the wrong ticket", {skip}, async t => {
  const {tab, sent, queries} = await setup(t);
  queries.cleanup_job_get = {...job, task_id: "another"};
  await openJob(tab);
  await shows(tab, "The cleanup job changed");
  assert.equal(sent.length, 0);
});

test("Chromium settles only reported losses with the authoritative path, identity and revision", {skip}, async t => {
  const {tab, sent, queries} = await setup(t);
  const file = {family: "source_capture", project_id: project, record_id: "file", relative_path: "media/one", authority_record_id: "authority"};
  queries.storage_missing_list = {project_id: project, files: [{...file, revision: 4, state: "unsettled"},
    {...file, revision: 6, state: "uncheckable"}]};
  queries.attachment_missing_list = {project_id: project, attachments: [{attachment_id: "original", revision: 7, state: "unsettled"}]};
  await openStorage(tab, "Missing files");
  await shows(tab, "uncheckable");
  assert.equal(await tab.run(() => document.querySelectorAll("dialog section button").length), 1);
  await confirm(tab, "Confirm missing storage item");
  await shows(tab, "Loss recorded");
  await press(tab, "Close");
  await openStorage(tab, "Missing attachments");
  await confirm(tab, "Confirm missing attachment");
  await shows(tab, "Loss recorded");
  assert.deepEqual(methods(sent), ["storage_missing_settle", "attachment_missing_settle"]);
  const {project_id, ...identity} = file;
  assert.deepEqual(sent[0].args, {...identity, expected_revision: 4});
  assert.deepEqual(sent[1].args, {attachment_id: "original", expected_revision: 7});
  assert.ok(sent.every(row => row.project_id === project_id));
});

test("Chromium backup retention is installation-wide, bounded and independent of legacy answers", {skip}, async t => {
  const {tab, sent} = await setup(t);
  await openStorage(tab, "Save backup retention");
  await fill(tab, {backup_keep_count: "0"});
  assert.equal(await tab.run(() => document.querySelector('[name="backup_keep_count"]').validity.rangeUnderflow), true);
  await fill(tab, {backup_keep_count: "2"});
  await tab.until("retention", () => Boolean(document.querySelector("dialog pre")));
  assert.deepEqual(methods(sent), ["backup_retention_set"]);
  assert.deepEqual(sent[0].args, {backup_keep_count: 2});
  assert.equal(sent[0].project_id, undefined);
});

test("L197 L199 Chromium waits on queued backup and restore operations and fails closed on terminal error", {skip}, async t => {
  const {tab, sent} = await setup(t);
  await tab.run((previewData, planData) => {
    const baseFetch = window.fetch;
    const ops = new Map();
    let seq = 0;
    window.waitLog = [];
    window.failNextWait = null;
    window.fetch = async (url, init) => {
      if (typeof url === "string" && url.startsWith("/v1/operations/") && url.includes("/wait")) {
        window.waitLog.push(url);
        const opId = url.split("/")[3];
        const entry = ops.get(opId);
        if (window.failNextWait) {
          const code = window.failNextWait;
          window.failNextWait = null;
          return Response.json({command_id: entry.command_id, operation_id: opId, command_outcome: "rejected",
            wait: {finished: true}, error: {code, details: {}}}, {status: 409});
        }
        if (entry.polls-- > 0) {
          return Response.json({command_id: entry.command_id, operation_id: opId, command_outcome: "accepted",
            wait: {finished: false}, data: {id: opId, state: "running", revision: 1}});
        }
        return Response.json({command_id: entry.command_id, operation_id: opId, command_outcome: "succeeded",
          wait: {finished: true}, data: entry.data});
      }
      const res = await baseFetch(url, init);
      const method = typeof url === "string" ? url.split("/").at(-1) : "";
      if (!["restore_preview", "backup_prune_preview", "backup_prune"].includes(method)) return res;
      const body = await res.json();
      const opId = `66666666-2222-4333-8444-55555555555${++seq}`;
      const data = method === "restore_preview" ? previewData : method === "backup_prune_preview" ? planData : {retired: 1};
      ops.set(opId, {command_id: body.command_id, polls: method === "restore_preview" ? 1 : 0, data});
      return Response.json({command_id: body.command_id, status: "queued", proof_kind: "browser_authelia_session",
        result: {id: opId, state: "queued", revision: 1}});
    };
  }, preview, inventory(false));
  await openStorage(tab, "Preview restore");
  await fill(tab, {backup_id});
  await shows(tab, "Restore rehearsal verified");
  await press(tab, "Close");
  await plan(tab);
  await confirm(tab, "Apply prune");
  await shows(tab, "Retirement result recorded");
  await press(tab, "Close");
  await tab.run(() => { window.failNextWait = "BACKUP_INCOMPLETE"; });
  await openStorage(tab, "Preview restore");
  await fill(tab, {backup_id});
  await shows(tab, "BACKUP_INCOMPLETE");
  assert.equal(await tab.run(() => document.querySelector("dialog[open]").innerText.includes("Retry exact request")), false);
  assert.equal((await tab.run(() => window.waitLog)).length, 5);
  assert.deepEqual(methods(sent), ["restore_preview", "backup_prune_preview", "backup_prune", "restore_preview"]);
  assert.deepEqual(tab.problems, []);
});
