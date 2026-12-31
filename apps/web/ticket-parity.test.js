import assert from "node:assert/strict";
import {createHash} from "node:crypto";
import {test} from "node:test";
import {installDrafts, installSessionDrafts} from "./testing/native-drafts.js";
import {clickWhenReady as click, fill, openTicket as ticket, press, project, skip, submit} from "./testing/owner-browser.js";

const keep = {id: "a", text: "Keep", required_proof: ["native"], required_council: "mini"};
const duplicate = {id: "b", text: "Keep", required_proof: ["installed"]};
for (const editor of ["title", "acceptance"]) {
  test("Chromium preserves an identified wording correction in " + editor, {skip}, async t => {
    const {tab, sent} = await ticket(t, [keep]);
    await edit(tab, editor);
    await submit(tab, {acceptance: "Keep."});
    assert.deepEqual(sent[0].args.patch.acceptance, [{...keep, text: "Keep."}]);
  });

  test("Chromium requires explicit row matches for ambiguous replacements in " + editor, {skip}, async t => {
    const {tab, sent} = await ticket(t, [keep, duplicate]);
    await edit(tab, editor);
    await fill(tab, {acceptance: "First\nSecond"});
    await tab.until("choose originals", () => document.querySelector("dialog").innerText.includes("Match each line"));
    assert.deepEqual(sent, []);
    await tab.run(() => {
      const choices = document.querySelectorAll("dialog select:not([name])");
      choices[0].value = "1";
      choices[1].value = "0";
    });
    await submit(tab, {});
    assert.deepEqual(sent[0].args.patch.acceptance, [{...duplicate, text: "First"}, {...keep, text: "Second"}]);
  });

  test("Chromium preserves authoritative proofs and IDs through projected " + editor + " edits", {skip}, async t => {
    const rows = editor === "title" ? [keep] : [keep, duplicate];
    const {tab, sent} = await ticket(t, rows);
    await edit(tab, editor);
    const original = await tab.run(() => document.querySelector("dialog [name=acceptance]").value);
    assert.equal(original, rows.map(row => row.text).join("\n"));
    await submit(tab, {acceptance: original + "\nAppend"});
    assert.deepEqual(sent[0].args.patch.acceptance, [...rows, "Append"]);
    assert.deepEqual(tab.problems, []);
  });
}

test("Chromium blocks stale, ambiguous and unavailable acceptance metadata before any edit", {skip}, async t => {
  const {tab, sent, media} = await ticket(t, [keep, duplicate]);
  await edit(tab, "title");
  await fill(tab, {acceptance: "Keep"});
  await tab.until("duplicate", () => document.querySelector("dialog").innerText.includes("which duplicate"));
  const {task} = media.values.task_context;
  for (const current of [{...task, revision: 2}, {...task, acceptance: [duplicate, keep]}, {...task, acceptance: []}, null]) {
    media.values.task_context = {project_id: project, task: current};
    await fill(tab, {acceptance: "Keep\nKeep\nAppend"});
    await tab.until("no write", () => document.querySelector("dialog").innerText.includes("Could not verify acceptance"));
  }
  assert.deepEqual(sent, []);
  assert.deepEqual(tab.problems, []);
});

async function edit(tab, name) {
  await click(tab, '[data-key="detail:more"]');
  await click(tab, '[data-key="edit-form:' + name + '"]');
}

async function change(tab, values) {
  return tab.run(fields => {
    for (const [name, value] of Object.entries(fields)) {
      const input = document.querySelector("dialog form").elements.namedItem(name);
      input.value = value;
      for (const event of ["input", "change"]) input.dispatchEvent(new Event(event, {bubbles: true}));
    }
  }, values);
}

test("Chromium edits the complete ticket, restores unsaved fields and clears them after a receipt", {skip}, async t => {
  const {tab, sent} = await ticket(t);
  await edit(tab, "title");
  const changes = {title: "First revised", brief: "Details", outcome: "Opens", priority: "urgent", tag_ids: "a, b", acceptance: "A\nB"};
  await change(tab, changes);
  await press(tab, "Close");
  await edit(tab, "title");
  await tab.until("restored outcome", () => document.querySelector("dialog [name=outcome]")?.value === "Opens");
  await submit(tab, {});
  const {patch, task_id, expected_revision} = sent[0].args;
  assert.equal(task_id, "ticket-one");
  assert.ok(expected_revision > 0);
  assert.deepEqual(patch, {title: changes.title, brief: "Details\n\nExpected outcome:\nOpens", priority: "urgent",
    tag_ids: ["a", "b"], acceptance: ["A", "B"], ...(patch.kind ? {kind: "work"} : {})});
  await edit(tab, "title");
  assert.equal(await tab.run(() => document.querySelector("dialog [name=outcome]").value), "");
  assert.deepEqual(tab.problems, []);
});

test("Chromium scopes worker choices by project, lifecycle, role and policy, and recovers stale edits", {skip}, async t => {
  const {tab, media, sent} = await ticket(t);
  const roles = {implementer: {providers: ["claude"]}};
  media.values.policy_get = {revision: 7, policy: {roles, allowed_providers: ["codex", "claude"],
    task_kind_overrides: [{kind: "work", roles}, {kind: "bug", roles: {implementer: {providers: ["codex"]}}}]}};
  await tab.run(id => {
    const agent = {project_id: id, id: "allowed", provider: "claude", label: "Builder", role: "worker", lifecycle: "current"};
    const original = window.fetch;
    window.policyReads = [];
    window.fetch = (path, init) => {
      if (String(path).includes("policy_get")) policyReads.push([init.method, String(path)]);
      if (!String(path).startsWith("/v1/agents?")) return original(path, init);
      return Response.json({data: {rows: [agent, {...agent, id: "denied", provider: "codex"}, {...agent, id: "old", lifecycle: "ended"},
        {...agent, id: "other", project_id: "elsewhere"}, {...agent, id: "assistant", role: "assistant"}]}});
    };
    window.checklistDrafts = {
      get: async key => key[0] === "ticket-assignee" ? JSON.stringify({revision: "0", fields: {
        planned_assignee: "agent", session_id: "allowed", assignment_reason: "Knows this feature"}}) : "",
      set: async () => {}, clear: async () => {},
    };
  }, project);
  await click(tab, '[data-key="edit-fact:assignee"]');
  await press(tab, "Restore my changes");
  await tab.until("worker list", () => document.querySelector('dialog [aria-label="Eligible worker"]')?.value === "allowed");
  assert.deepEqual(await tab.run(() => policyReads), [["GET", "/v1/queries/policy_get?project_id=" + project + "&task_id=ticket-one"]]);
  assert.deepEqual(await tab.run(() => [...document.querySelectorAll('dialog [aria-label="Eligible worker"] option')].map(o => o.text)),
    ["Choose a worker", "Builder · claude"]);
  await submit(tab, {});
  assert.deepEqual(sent[0].args.patch, {planned_assignee: {kind: "agent", session_id: "allowed", provider: "claude"},
    assignment_reason: "Knows this feature"});
  assert.ok(sent[0].args.expected_revision > 0);
});

test("Chromium previews the archive plan and requires separate confirmation before cleanup", {skip}, async t => {
  const {tab, sent, media} = await ticket(t);
  const preview = "ac00d00f-0000-4000-8000-000000000000";
  media.command = name => name === "attachment_cleanup_preview" ? {
    project_id: project, task_id: "ticket-one", task_revision: 1, cleanup_preview_id: preview,
    attachment_ids: ["clip"], clean_bytes: 1000, retained_bytes: 500, held_bytes: 200,
    holds: [{attachment_id: "proof", reasons: ["activeWork"]}],
  } : null;
  await edit(tab, "archive");
  await fill(tab, {reason: "Finished"});
  await tab.until("impact", () => document.querySelector("dialog").innerText.includes("activeWork"));
  assert.deepEqual(sent.map(row => row.url), ["/v1/commands/attachment_cleanup_preview"]);
  assert.equal(await tab.run(() => document.querySelector("dialog [name=cleanup]").checked), false);
  await submit(tab, {cleanup: true});
  assert.deepEqual(sent.at(-1).args, {action: "archive", task_id: "ticket-one", expected_revision: 1, reason: "Finished",
    cleanup: true, cleanup_preview_id: preview});
});

test("Chromium blocks archive confirmation for a preview from another ticket revision", {skip}, async t => {
  const {tab, sent, media} = await ticket(t);
  media.command = () => ({
    project_id: project, task_id: "ticket-one", task_revision: 2, cleanup_preview_id: "ac00d00f-0000-4000-8000-000000000000",
    attachment_ids: [], clean_bytes: 0, retained_bytes: 0, held_bytes: 0, holds: [],
  });
  await edit(tab, "archive");
  await fill(tab, {});
  await tab.until("stale preview", () => document.querySelector("dialog").innerText.includes("Refresh the ticket first"));
  assert.equal(await tab.run(() => document.querySelector("dialog").innerText.includes("Confirm archive")), false);
  assert.deepEqual(sent.map(row => row.url), ["/v1/commands/attachment_cleanup_preview"]);
});

test("Chromium chooses a live link target, omits self and clears the prerequisite flag for duplicates", {skip}, async t => {
  const {tab, sent} = await ticket(t);
  await tab.run(id => {
    const original = window.fetch;
    window.fetch = (path, init) => {
      const query = new URL(path, location.href).searchParams;
      if (query.get("text") !== "Second") return original(path, init);
      const rows = ["ticket-one", "ticket-two", "unrelated"].map((key, index) => ({
        ticket: {id: key, project_id: index === 2 ? "other" : id, key: "ID-" + (index + 1), title: "Second"}}));
      return Response.json({data: {tickets_page: {units: rows}}});
    };
  }, project);
  await edit(tab, "links");
  await press(tab, "Link ticket");
  await tab.run(() => {
    const search = document.querySelector("dialog [type=search]");
    search.value = "Second";
    search.dispatchEvent(new Event("input"));
  });
  await press(tab, "ID-2 · Second");
  assert.equal(await tab.run(() => document.querySelectorAll("dialog .owner-option").length), 1);
  await click(tab, 'dialog [name="required"]');
  await change(tab, {relation: "duplicate_of"});
  await submit(tab, {});
  assert.equal(sent[0].args.target_task_id, "ticket-two");
  assert.equal(sent[0].args.relation, "duplicate_of");
  assert.equal(sent[0].args.required, false);
});

const task = "ticket-one";
const direct = {project_id: project, task_id: task, writable: true, token: "verified",
  recipients: [{session_id: "agent", display: "Builder", role: "holder", authorization_generation: "3"}]};

for (const mode of ["web", "Close", "Escape", "other window", "departed agent"]) {
  test("Keep a private ticket draft addressed to its verified agent · " + mode, {skip}, async t => {
    const {tab, sent, media} = await ticket(t);
    const dest = structuredClone(direct);
    dest.recipients.push({session_id: "other", display: "Coordinator", role: "orchestrator", authorization_generation: "9"});
    media.values.task_context = {owner_note_destination: dest};
    if (mode !== "web") await installDrafts(tab, {text: null, draftVersion: "0", alternatives: {}, generation: "0"});
    media.command = noteReply;
    await click(tab, '[data-key="detail:note"]');
    await tab.until("Builder listed", () => document.querySelector('dialog[open] option[value="session:agent"]'));
    await tab.send("Input.insertText", {text: "Quick update?"});
    assert.ok(await tab.run(() => {
      const form = document.querySelector("dialog[open] form");
      form.elements.audience.value = "session:agent";
      form.elements.audience.dispatchEvent(new Event("change", {bubbles: true}));
      return !form.elements.session.closest("details").open && !form.querySelector("input[type=file]").closest("details").open;
    }));
    if (mode === "Escape") {
      await tab.send("Input.dispatchKeyEvent", {type: "keyDown", key: "Escape", code: "Escape", windowsVirtualKeyCode: 27});
      await tab.until("dismissed", () => !document.querySelector("dialog[open]"));
    } else await press(tab, "Close");
    if (mode === "departed agent") dest.recipients.shift();
    if (mode === "other window") await tab.run(() => { saved.draftVersion = "27"; });
    await click(tab, '[data-key="detail:note"]');
    if (mode === "departed agent") {
      await tab.until("departed recipient", () => document.querySelector("dialog[open] [name=audience]").selectedOptions[0].textContent.includes("unavailable"));
      await fill(tab, {});
      await tab.until("blocked", () => document.querySelector("dialog[open]").innerText.includes("Reopen this note"));
      assert.deepEqual(sent, []);
      return;
    }
    if (mode === "other window") {
      await tab.until("same text from a new version", () => document.querySelector("dialog[open] textarea").value === "Quick update?");
      await fill(tab, {});
      await tab.until("recipient required", () => document.querySelector("dialog[open] form > [role=alert]").textContent.includes("Choose a recipient"));
      assert.deepEqual(sent, []);
      await change(tab, {audience: "session:agent"});
    }
    await tab.until("Scoped draft restored", () => {
      const form = document.querySelector("dialog[open] form");
      return form?.elements.body.value === "Quick update?" && form.elements.audience.selectedOptions[0].textContent.includes("Builder");
    });
    assert.deepEqual(sent, []);
    await submit(tab, {});
    assert.deepEqual(sent[0].args.recipient, {kind: "session", session_id: "agent"});
    assert.equal(sent[0].args.expected_recipient_generation, "3");
    assert.equal(sent[0].args.audience, undefined);
    assert.equal(sent[0].args.expected_destination, undefined);
    if (mode !== "web") await tab.until("confirmed draft cleared", () => saved.text === null);
    assert.deepEqual(tab.problems, []);
  });
}

for (const reason of ["rejected lookup", "different project", "changed generation", "missing generation", "missing participant"]) {
  test("Chromium refuses a direct ticket note on " + reason, {skip}, async t => {
    const {tab, sent, media} = await ticket(t);
    const dest = structuredClone(direct);
    media.values.task_context = {owner_note_destination: dest};
    if (reason === "rejected lookup") await tab.run(() => {
      const original = window.fetch;
      window.fetch = (path, init) => String(path).includes("/queries/task_context") ? Promise.reject(new Error("Offline")) : original(path, init);
    });
    if (reason === "different project") dest.project_id = "another";
    if (reason === "missing generation") delete dest.recipients[0].authorization_generation;
    if (reason === "missing participant") dest.recipients = [];
    await click(tab, '#detail [data-segment="notes"]');
    await click(tab, '[data-key="notes:focus-strip"]');
    if (reason === "changed generation") {
      await tab.until("first lookup", () => document.querySelector("dialog").innerText.includes("Builder"));
      dest.recipients[0].authorization_generation = "4";
    }
    await fill(tab, {body: "Please check", session: "agent"});
    await tab.until("blocked", () => document.querySelector("dialog")?.innerText.includes("Reopen this note"));
    assert.deepEqual(sent, []);
    assert.deepEqual(tab.problems, []);
  });
}
const mention = {kind: "session", session_id: "agent", authorization_generation: "3"};
function noteReply(name, args) {
  if (name === "attachment_add") return {id: "photo", task_id: task, project_id: project, sha256: args.expected_sha256};
  if (name === "message_mentions_prepare") {
    const proof = {parser: "ordinary-mentions-1", body_sha256: createHash("sha256").update(args.body).digest("hex")};
    if (args.selections.length) return {...proof, state: "prepared", mention_target: "selected"};
    const candidates = [mention, {...mention, session_id: "other"}].map(target => ({target, project_id: project, provider: "claude", label: "Painter"}));
    return {...proof, state: "needs_selection", tokens: [{query: "Painter", start: 3, end: 11, state: "ambiguous", candidates}]};
  }
  if (name === "message_send") return {project_id: project, message_id: "20000000-0000-4000-8000-000000000002",
    delivery_status: "queued", deliveries: [{id: "30000000-0000-4000-8000-000000000003", recipient_session_id: "agent", state: "queued"}]};
  return null;
}

async function ambiguousNote(t) {
  const {tab, sent, media} = await ticket(t);
  media.values.task_context = {owner_note_destination: {project_id: project, task_id: task, writable: true, token: "exact",
    recipients: [{display: "Painter", role: "holder", session_id: "agent", authorization_generation: "3"}]}};
  media.command = noteReply;
  await click(tab, '#detail [data-segment="notes"]');
  await click(tab, '[data-key="notes:focus-strip"]');
  await tab.run(() => {
    const clipboardData = new DataTransfer();
    clipboardData.items.add(new File(["photo"], "photo@2.png", {type: "image/png"}));
    document.querySelector("dialog form").dispatchEvent(new ClipboardEvent("paste", {clipboardData}));
  });
  await tab.run(() => { window.confirm = () => false; });
  await press(tab, "Close");
  assert.ok(await tab.run(() => document.querySelector("dialog[open] input[type=file]").closest("details").open));
  await fill(tab, {body: "Hi @Painter", audience: "holder"});
  await tab.until("ambiguous tag", () => !!document.querySelector('dialog option[value="0"]'));
  assert.equal(sent.filter(item => /message_send|attachment_add/.test(item.url)).length, 0);
  await tab.run(() => { document.querySelector('dialog option[value="0"]').selected = true; });
  return {tab, sent, media};
}

for (const failure of ["uploads", "message_mentions_prepare"]) {
  test("Chromium re-prepares only the newly selected mention after failed " + failure, {skip}, async t => {
    const {tab, sent, media} = await ambiguousNote(t);
    media.command = (name, args) => {
      const reply = noteReply(name, args);
      if (reply?.mention_target) reply.mention_target = "plan-" + args.selections[0].target.session_id;
      return reply;
    };
    await tab.run(endpoint => {
      const original = window.fetch;
      window.fetch = (path, init) => {
        if (!String(path).endsWith("/" + endpoint)) return original(path, init);
        window.fetch = original;
        return Promise.reject(new Error("Interrupted"));
      };
    }, failure);
    await fill(tab, {});
    await tab.until("editable retry", () => !document.querySelector("dialog fieldset").disabled &&
      document.querySelector('dialog [type="submit"]').textContent === "Try again");
    await tab.run(() => { document.querySelector('dialog option[value="1"]').selected = true; });
    await submit(tab, {});
    const prepared = sent.filter(row => row.url.endsWith("message_mentions_prepare"));
    assert.equal(prepared.at(-1).args.selections[0].target.session_id, "other");
    assert.deepEqual(sent.filter(row => row.url.endsWith("message_send")).map(row => row.args.mention_target), ["plan-other"]);
    assert.deepEqual(tab.problems, []);
  });
}

test("Chromium preserves pasted media and resolves ambiguous mentions against the exact scoped note", {skip}, async t => {
  const {tab, sent} = await ambiguousNote(t);
  await submit(tab, {});
  const resolutions = sent.filter(item => item.url.endsWith("message_mentions_prepare"));
  assert.deepEqual(resolutions.at(-1).args.selections, [{start: 3, end: 11, target: mention}]);
  const args = sent.at(-1).args;
  assert.equal(args.body, "Hi @Painter\n\nAttachment: photo＠2.png");
  assert.equal(args.mention_target, "selected");
  assert.equal(args.expected_destination, "exact");
  assert.equal(args.audience, "holder");
  assert.equal(args.content.blocks[1].attachment_ref.attachment_id, "photo");
  assert.equal(sent.filter(item => item.url.endsWith("attachment_add")).length, 1);
  assert.deepEqual(tab.problems, []);
});

test("Chromium retries the exact uncertain note even if the disabled mention picker changes", {skip}, async t => {
  const {tab, sent, media} = await ambiguousNote(t);
  let lost = true;
  media.command = (name, args) => {
    if (name === "message_send" && lost) { lost = false; return {}; }
    return noteReply(name, args);
  };
  await fill(tab, {});
  await tab.until("locked retry", () => document.querySelector('dialog [type="submit"]').textContent === "Retry exact request");
  await tab.run(() => { document.querySelector('dialog option[value="1"]').selected = true; });
  await submit(tab, {});
  const sends = sent.filter(row => row.url.endsWith("message_send"));
  assert.equal(sends.length, 2);
  assert.deepEqual(sends[0], sends[1]);
  assert.equal(sent.filter(row => row.url.endsWith("message_mentions_prepare")).length, 2);
  assert.deepEqual(tab.problems, []);
});

test("Chromium uses an existing managed original without uploading it again", {skip}, async t => {
  const {tab, sent, media} = await ticket(t);
  media.command = noteReply;
  await tab.run(id => {
    const original = window.fetch;
    const row = {id: "earlier", task_id: "ticket-one", project_id: id, availability: "available", display_name: "proof.pdf",
      sha256: "b".repeat(64), media_type: "application/pdf"};
    window.fetch = (path, init) => String(path).includes("/ticket-one/attachments?")
      ? Response.json({data: {rows: [row, {...row, id: "private", is_reference: true}, {...row, id: "old", availability: "cleaned"}]}})
      : original(path, init);
  }, project);
  await click(tab, '#detail [data-segment="notes"]');
  await click(tab, '[data-key="notes:focus-strip"]');
  await press(tab, "Use existing ticket files");
  await click(tab, 'dialog input[type=checkbox]:not([name])');
  await submit(tab, {body: "Already attached"});
  assert.equal(sent.length, 1);
  const block = sent[0].args.content.blocks[1];
  assert.equal(block.media_kind, "pdf");
  assert.deepEqual(block.attachment_ref, {attachment_id: "earlier", sha256: "b".repeat(64), representation: "original"});
});

test("Chromium keeps the complete desktop draft through reload and a stale ticket revision", {skip}, async t => {
  const {tab, sent} = await ticket(t);
  await tab.run(installSessionDrafts);
  await edit(tab, "title");
  await change(tab, {title: "From journal", outcome: "Runs", acceptance: "Works", tag_ids: "one", priority: "high"});
  await tab.run(() => {
    const key = Object.keys(sessionStorage).find(k => k.includes("ticket-details"));
    const record = JSON.parse(sessionStorage.getItem(key));
    sessionStorage.setItem(key, JSON.stringify({...record, revision: "0"}));
  });
  await tab.send("Page.addScriptToEvaluateOnNewDocument", {source: "(" + installSessionDrafts.toString() + ")()"});
  await tab.send("Page.reload");
  await tab.until("new page", () => !!document.querySelector("button.ticket") && !document.querySelector("dialog[open]"));
  await click(tab, 'button[data-key^="triage:"]');
  await click(tab, 'button.ticket[data-key*="ticket-one"]');
  await edit(tab, "title");
  await press(tab, "Restore my changes");
  await submit(tab, {});
  const {patch, expected_revision} = sent[0].args;
  assert.equal(expected_revision, 1);
  assert.equal(patch.title, "From journal");
  assert.deepEqual(patch.tag_ids, ["one"]);
  assert.deepEqual(patch.acceptance, ["Works"]);
  assert.equal(patch.priority, "high");
  assert.match(patch.brief, /Runs/);
});
