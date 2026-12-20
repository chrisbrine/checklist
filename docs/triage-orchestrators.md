# Triage orchestrator contract

**Contract (CL-269, owner direction 24 October 2026).** A Triage is the work list of one orchestrator, which is one actual Codex or Claude conversation. A Triage holds 0 or more tickets, and its orchestrator receives every communication about them. This contract applies to every project. CL-125 implements ownership and membership, CL-248 implements message routing and CL-126 implements the app view. The [retired rules](#retired-rules) are history; the running server's discovered tools remain authoritative for what a call does.

This contract replaces the separate project orchestrator registry that CL-124 planned (registrations, participant groups, a shared inbox, request take, handoff and close, and an Orchestrators tab). That registry was never built and is not planned. The CL-124 [conversation content](conversation-content.md) contract stays.

The [Triage orchestrator schema](../contracts/triage-orchestrator.schema.json) and its [synthetic example](../examples/triage-orchestrator.json) describe a bounded snapshot of one orchestrated Triage, its members and holders, and the deliveries of one default ticket note. They are not command inputs or complete history. Service validation must enforce same-project references, one Triage per ticket, one orchestrated Triage per conversation per project, verified native identity, current grants and generations.

## Product rules

These rules are product invariants for every project. Project workflow policy (pass names, pass sizes, review cadence, which conversation implements or reviews) is editable project policy and cannot change them.

1. A Triage is the work list of one orchestrator. It holds 0 or more tickets. There is no minimum size.
2. A Triage with no orchestrator is a **plan** (for example "Pass 5"). Plans are optional; a project that does not plan never has one.
3. One conversation orchestrates at most one Triage per project. `triage_orchestrate` `start` with no Triage creates the caller's Triage (optional name; default `<Provider> · <short thread id>`). `start` with a plan makes the caller its orchestrator, only when the caller has no orchestrated Triage in that project. A second active Triage for the same conversation in the same project is refused with a clear error.
4. A ticket is in at most one Triage at a time.
5. A ticket moves into the orchestrator's Triage when that orchestrator handles it: its own `work_claim`, `batch_claim`, review claim, `work_takeover` (including recovery of its own claim) or handoff acceptance, or an explicit add. Only the orchestrator, or the owner in the app, adds tickets to or removes tickets from a Triage that has an orchestrator (CL-780). Any eligible agent can still edit a plan.
6. A claim by another session (a subagent, sub-thread or helper conversation) does not move the ticket. That session becomes the **ticket holder**, and the ticket stays in the orchestrator's Triage. Dispatch pattern: the orchestrator adds the ticket to its Triage, then hands it out. A new ticket joins no Triage by itself, because split and follow-up tickets go to the next unstarted plan. An orchestrator adds a ticket that it creates during a pass with `task_create` `triage_id` or says why not; the `task_create` reply states the membership (CL-411).
7. A claim on a ticket in a plan removes the ticket from the plan (and, when the claimant orchestrates a Triage, moves it there by rule 5).
8. Status changes do not remove membership. A ticket leaves a Triage only when it is Done or canceled, when another orchestrator handles it, or when it is removed.
9. A Triage has no phase. Each ticket's status gives its phase. A frozen [batch](batches.md) keeps its own phase and its current guards.
10. Submission keeps the ticket in the implementing Triage and records that Triage as its **return Triage**. A review claim by another orchestrator moves the ticket to that orchestrator's Triage. A verdict that returns work to implementation (reject, `evidence_missing`, `not_run`, or `blocked` with `blocked_on:"implementation"`) moves the ticket back to the return Triage when that Triage still has an orchestrator; otherwise the ticket leaves to no Triage.
11. `finish` ends orchestration with a reason. A Triage that still has tickets becomes a plan for a successor to start or take over. An empty Triage with no orchestrator, including a plan that empties, archives automatically with its history kept.
12. Claims, review independence, contributor records, batches, Epics, takeover rules, Human Requests and "silence never releases a claim" do not change. A project with no orchestrator works as before, with no setup and no empty screen.

Every move closes the old membership interval with a reason (`orchestrator_claim`, `orchestrator_review_claim`, `plan_claim`, `verdict_return`, `done`, `canceled`, `removed`, `other_orchestrator`) and opens the new one. Membership intervals, departure records and frozen batch snapshots stay in history. A move never changes a ticket's primary Epic, claim, planned assignee or status.

### Membership moves

| Event | Ticket in the caller's Triage | Ticket in another orchestrated Triage | Ticket in a plan | Ticket in no Triage |
|---|---|---|---|---|
| Orchestrator's own claim, batch claim, review claim, takeover or handoff acceptance | Stays | Moves to the caller's Triage | Leaves the plan; joins the caller's Triage | Joins the caller's Triage |
| Claim by a session that orchestrates no Triage (subagent, helper) | Stays; that session is the holder | Stays | Leaves the plan | Stays in no Triage |
| Self-takeover by a session that orchestrates no Triage | — | Stays | Stays in the plan | Stays in no Triage |
| Submission | Stays; return Triage recorded | Stays; return Triage recorded | Not applicable (a claim left the plan) | Stays in no Triage |
| Verdict that returns work to implementation | Moves to the return Triage when it has an orchestrator, else leaves | Same | Same | Same |
| Pass verdict without Done, reviewer-side `blocked`, ordinary status action, note, metadata edit | Stays | Stays | Stays | Stays |
| Done or canceled | Leaves | Leaves | Leaves | Not applicable |

### Claim and dispatch grouping nudge (CL-423)

Before the first dispatch, start your Triage with `triage_orchestrate action=start`: without `triage_id` to create your own Triage, or with the plan's `triage_id` to take that plan. Add each ticket with `group_membership action=add` before the helper claims it. Finish the old Triage before starting the next pass.

`work_claim` for implementation or review, every `batch_claim` item, `work_takeover` and an accepted top-level handoff return `triage_membership` after the ordinary membership move. It says whether the ticket is in your Triage, stays in another conversation's Triage with notes to both roles, or is in no Triage. An ungrouped helper receives the same text in `_checklist.notices`, a ready `start_command` and an `add_command` template. Ask the dispatching conversation to add the ticket to its own Triage; start your own only when you orchestrate this work. A caller that already orchestrates a Triage gets its existing `task_create` add guidance if membership is unexpectedly missing. These are observations and suggested calls; no automatic parent join is introduced. See [reply fields and exact texts](mcp-contract.md#claim-membership-replies-cl-423).

`codex_thread_start`, `work_handoff_offer` and `work_delegate` also return `triage_membership` when dispatching a ticket. These calls observe membership without moving the ticket. When the caller orchestrates a Triage and the ticket is outside it, the reply includes the `task_create` add text and a ready `add_command` with that Triage's current revision. With no caller Triage and no ticket Triage, it includes the same start guidance, ready `start_command` and `add_command` template as the claim reply. When the caller's own Triage needs recovery after re-enrollment, `codex_thread_start` names that Triage and gives a ready `triage_orchestrate action=resume` `resume_command` instead of start guidance; a conversation never starts a second Triage (CL-613). Otherwise it states the ticket's current membership.

The new Codex thread's prompt also names the ticket's current Triage and actual orchestrator session and says its claim keeps that membership and not to call `triage_orchestrate`. For an ungrouped ticket, it tells the new thread to ask the dispatching conversation to add it. For a plan member, it states that the plan has no orchestrator, the claim removes the ticket from that plan, and the dispatching conversation must add it to its own Triage. Preparation, native creation and fallback keep the same guidance; none grants a claim or changes membership.

`service_info.caller.orchestrated_triage` is `{triage_id,key,name}` or null for the current project binding. A worker's actual workspace resolves that project when omitted; a workspace-less caller explicitly selects `project_id`. The field never substitutes the service working directory or app selection and never returns another project's Triage. It also makes an unfinished earlier pass visible before a second start.

### Orchestrator lifecycle

After a host resume or restart, read the recovery notice and `service_info.native_recovery` before adding or dispatching. When your Triage shows `recovery_required`, use its ready `triage_orchestrate action=resume` command with the current revision and a reason. Checklist sends the notice to the conversation's new authorization generation for native relay and MCP pickup; it does not resume orchestration automatically. If the binding is current, call `action=checkpoint` instead. Checkpoint checks the recorded current session, including its principal, execution domain and authorization generation; it does not repair another binding.

A checkpoint or normal finish from the same session ID with a changed generation refuses `FORBIDDEN`. Its text first explains that a new installation or process of this conversation changed the binding, then gives the ready resume command. This is a binding recovery, not a second orchestrator. When that same session adds or removes a ticket in its Triage (`group_membership` add/remove or `task_create` with `triage_id`) before resuming, the call refuses `TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED` instead of `TRIAGE_ORCHESTRATED` (CL-779, CL-780). Its details carry `triage_id`, `orchestrator_session_id`, `expected_revision` and a ready `resume_command`, and the MCP `recovery.next_action` is that `triage_orchestrate action=resume` call; after the resume the same add or remove succeeds. A `task_bulk_edit` Triage add or remove reports the code per row instead: each refused row (in a preview's `rows`, and in `details.rows` of the `BULK_CONFLICT` that an apply returns) carries the same four fields, and the `BULK_CONFLICT` reply's `recovery.next_action` is the resume built from the first such row; after the resume, preview again and apply with the fresh `expected_membership`. Explicit removal from an orchestrated Triage is orchestrator-or-owner only, matching add (CL-780). A `TRIAGE_ORCHESTRATED` refusal means the refused call used a different session than the recorded orchestrator: check the Triage from the intended connection and do not start a second Triage. Its `recovery_step` says to send the orchestrator a note, or, when this conversation orchestrated the Triage under an earlier Checklist session ID, to take it over with a reason. A `resume` from a different session ID (for example a new provider process of the same T3 thread) also refuses `TRIAGE_ORCHESTRATED`, with `details.takeover_command` and an MCP `recovery.next_action` for `action=takeover` (the caller adds its own reason); resume never rebinds another session, so the generation fence is unchanged. An unrelated conversation uses reasoned takeover.

Re-enrollment reconciles every open orchestration of the session in the same transaction: with an unchanged binding it advances the record's authorization generation and keeps `binding_generation` at the old value (`triage_orchestration_recovery_required`, `orchestration_connection:recovery_required`, resume available); otherwise it fences the record (`triage_orchestration_fenced`). Triage views (`triage_list` `orchestration` and `triage_overview` `triage.orchestrator`, CL-780) report integer `binding_generation` (the bound generation, unchanged until resume), `authorization_generation` (the orchestration record's generation, advanced on compatible re-enrollment), and `session_current_authorization_generation` (the session's live authorization generation); `triage_list` keeps `session_authorization_generation` as a decimal-string compatibility alias of `binding_generation` for existing clients. The existing verified-recovery finish exception remains available; none of these notices grants authority.

`start`, `checkpoint`, `finish`, `takeover` and `resume` retain actual session receipts and history. After verified native closure and resumption of the same conversation, `service_info` and `session_inbox` expose that conversation's released claims, fenced notices and `recovery_required` orchestrations through the read-only `native_recovery` summary. `triage_orchestrate action=resume` with the current Triage revision and a nonempty reason rebinds its own orchestration in one step, subject to matching released-closure identity and current coordinator eligibility. The old record ends as `resumed` in history; a linked record binds the new generation. Member tickets, current claims and fixed batches stay unchanged, and released claims still require ordinary pickup. Reasoned `finish` followed by `start` remains available. Neither reading recovery nor rebind acknowledges a notice or revives an old claim. `takeover` of a Triage needs a different eligible session and a reason, makes the caller the orchestrator and keeps every member. A takeover by a conversation that already orchestrates another Triage in the project is refused under rule 3; that conversation finishes its own Triage first or moves the tickets by handling them. An ended route never implies abandonment and never makes a Triage a plan; only an explicit `finish`, `takeover` or verified `resume` changes its recorded authority.

The Triage's displayed status still derives from its members (uniform, Mixed or Empty). The Active section, its counts and its filters include only tickets whose own status category is active (owner decision, 22 October 2026). Orchestration is Triage information and never promotes a member into Active.

## Message routing

Each ticket has two roles:

- the **ticket holder**: the session with the active claim, plus its accepted subagents;
- the **Triage orchestrator**: the orchestrator of the Triage that holds the ticket.

| Rule | Behaviour |
|---|---|
| Default (`audience=all`) | A ticket note goes to both roles, one delivery per session. When the orchestrator is also the holder, it gets one delivery. The sender gets none. |
| `audience` field | New `message_send` field `audience=all\|holder\|orchestrator` (default `all`) in a closed schema. `holder`: the holder and its accepted subagents only; the note stays readable in ticket history. `orchestrator`: the Triage orchestrator only. |
| Exact recipient | The `recipient` field stays exactly `{"kind":"session","session_id":"<verified scoped session>"}`. `recipient` and `audience` cannot be combined; the call refuses atomically and saves no message. `audience=orchestrator` on a ticket whose Triage has no orchestrator also refuses. |
| Mandatory both | Owner directions, Human Request answers, review verdict notices, ticket takeover and handoff notices and work-health notices always reach both roles. `audience` cannot narrow them. A verdict notice is written after the verdict's Triage move, so it reaches the holder and the orchestrator of the return Triage, never the reviewer's own Triage; a reject notice goes out when the ticket lands in a Triage whose orchestrator is not the reviewer. |
| Copy labels | The orchestrator's delivery has `recipient_role=triage_orchestrator` and the label "Also sent to <provider · thread>, which holds <KEY>." The holder's delivery names the orchestrator copy. `session_inbox` and `message_delivery_list` show these roles and labels. |
| No holder | The orchestrator receives the note. |
| No holder and no orchestrator | The note is saved for pickup, then delivered once when a holder or an orchestrator joins, and to a new orchestrator after a Triage takeover (existing saved-note pickup, at most 50 per pickup). The current orchestrator receives the rest with `triage_orchestrate checkpoint`, at most 50 per call. |
| Triage note | `message_send` with `triage_id` and no `task_id` goes to that Triage's orchestrator, or to an exact recipient. An empty Triage is a valid subject. A plan needs an exact recipient, or the note is saved. |
| Project note | A note with no ticket and no Triage needs an exact recipient. |
| Reply allowance | The holder for `all` and `holder`; the orchestrator for `orchestrator`; the exact recipient as today. |

CL-248 implements this routing. Limits: a tagged mention note keeps its exact mention projection (holders and the tagged sessions); saved notes are delivered on the holder's or the orchestrator's `task_context` pickup and on `triage_orchestrate start`, `takeover`, `resume` or `checkpoint` (the result reports `saved_notes_delivered` and `saved_note_delivery_has_more`); each pickup delivers at most 50 notes, each note once, and while `saved_note_delivery_has_more` is true the current orchestrator calls `checkpoint` again for the next ones; the orchestrator's own saved notes are not delivered to it; a correction (`correction_of`) uses the same holder and orchestrator route and never reaches its sender; a Triage-note reply (`reply_to`) without a recipient goes to the original note's author; the orchestrator copy needs the orchestrator session's current authorization generation to equal the orchestration record, otherwise `audience=orchestrator` and Triage notes refuse `RECIPIENT_CHANGED`; `audience` other than `all` with a `requires_action` direction, correction or mention plan refuses `INVALID_INPUT`; a missing orchestrator for `audience=orchestrator` refuses `TRIAGE_ORCHESTRATOR_REQUIRED`. Every refusal saves no message. The stored message keeps `audience` and, when no role could receive it, `pickup_pending`; each delivery keeps `recipient_role` and its `label`.

The project policy field `coordinator_session_id` no longer routes anything; the Triage orchestrator replaces it. New policy saves do not accept it, and old values stay readable in exports and history. Delivery states stay truthful: saved for pickup, queued for an exact recipient and that recipient's acknowledgment are separate, and a missing reply never means failure, acknowledgment or completion. No route broadcasts to other sessions, wakes a native model, adds grants or routes to an assistant.

### Copies missed during binding recovery (CL-461)

When a stored member-ticket note omits its orchestrator copy because the binding's authorization generation is stale, the stored message and `message_send` reply include `delivery_omissions`. Each entry records `message_id,project_id,recipient_session_id,recipient_role:"triage_orchestrator",triage_id,orchestration_id,binding_authorization_generation,recipient_display,state:"not_delivered_binding_stale",reason`. It is send-time evidence: it has no delivery ID and creates no queued delivery. A Human Request answer includes the same entry in the request's `continuation_deliveries`, alongside any actual delivery snapshots. The owner request view shows that the Triage binding needs resume. See the [recovery projection schema](../contracts/triage-note-recovery.schema.json) and [example](../examples/triage-note-recovery.json).

After an authorized `resume`, Checklist delivers the missed notes to that conversation in pages of at most 50. The reply returns the queued-receipt array `missed_notes_delivered` and the flag `missed_note_delivery_has_more`; while the latter is true, call `checkpoint` again. These fields are separate from saved-note pickup. Replaying a resume or checkpoint adds no second delivery.

New notes qualify through a stored omission naming that Triage, original orchestration and recipient conversation. No note qualifies if it already has a delivery to that conversation in any generation. Resume retains its own orchestration ancestry, so later stale periods remain distinct and earlier undelivered omissions remain eligible. The ticket may have left the Triage since the note was sent: the send-time omission still establishes membership. The orchestrator's own notes, ordinary holder-only or exact-recipient notes, and notes already delivered through a mention or another route do not become missed copies. Recovery preserves the omission as history after a real delivery is added. It changes no claim, grant, takeover rule or resume eligibility.

Older messages written before omission recording can qualify only through positive stored facts. Their route must identify default handlers (`ordinary_routing:"handlers"`) or a mandatory notice: a Human Request answer (`human_request_id`), an owner direction (`requires_action`), a system `work_health` or `project_context_changed` notice, or the first takeover/handoff notice named by a retained command result. A linked role-change notice must match the result's project, ticket and author session, and the command principal. Only the first notice had the original orchestrator copy. Historical membership intervals and departures must place the ticket in this Triage when the note was written. For legacy current members without interval records, `joined_at` must precede the note. Durable record order breaks ties when an interval, departure and note share the same timestamp.

This legacy fallback scans only after the matching verified native-closure record and through the last message captured by the explicit resume. Explicit-recipient, mention-only and ambiguous older notes are never inferred as default copies. An exact-recipient role-change notice can qualify through its retained command link. If that result has expired and no route marker remains, recovery cannot prove the missing copy and leaves the notice in ticket history. New omissions and eligible legacy notes share the same 50-note missed-copy page. Once that recovery is exhausted, checkpoints stop scanning this history until another stale binding is explicitly resumed.

## Store upgrade rules

The store upgrade that introduces this model (CL-125) converts existing data as follows:

1. Active orchestrations are kept with their Triage, receipts and history.
2. A Triage with tickets and no active orchestration becomes a plan.
3. A ticket in several Triages keeps the orchestrated one; if none or several are orchestrated, it keeps the newest. Each other membership closes with a recorded exit (`upgrade_single_membership`).
4. A conversation with two active orchestrated Triages in one project keeps both until it finishes one. Until then, new work it handles joins the Triage it started last.
5. An empty Triage with no orchestrator archives, with its history kept.
6. The old Triage `phase` and the policy `coordinator_session_id` stay readable as history labels; neither drives behaviour, with one display exception: the owner's `workspace_page` surface `triage_candidates` lists Review tickets for an older Triage that keeps the history label `review` (see [commands](mcp-contract.md)).

Before installing the upgrade over a working installation, qualify the exact staged code through complete startup and the protected pre-upgrade backup against an owned, consistent copy of the actual existing store, with its retained record families and required managed files (AGENTS.md; [WAL, upgrades and recovery](database-storage.md#wal-upgrades-and-recovery)). Synthetic fixtures alone do not establish compatibility. Never repair the live database by hand.

## Retired rules

These rules are superseded by this contract. They are history, not current or planned behaviour:

- the CL-124 project orchestrator registry: registrations, participant groups, the shared inbox, request take, handoff and close, the Orchestrators tab, and the planned `orchestrator_*` commands;
- the fixed Triage phase and its errors (`TRIAGE_PHASE_CONFLICT`, `TRIAGE_PHASE_REQUIRED`); the older phase stays as a history label;
- the two-ticket minimum and the singleton rule;
- "any individual status action removes all Triage memberships" and the work-arounds that exist only to keep membership;
- membership in several Triages;
- a separate Review Triage for each round;
- the project policy field `coordinator_session_id`.

## Implementation sequence

1. **CL-125, ownership and membership.** Orchestrator per Triage, one Triage per ticket, moves, plans, finish and automatic archive, no Triage phase, return Triage, tool descriptions, and the store upgrade above with its qualification. Core tests cover every rule.
2. **CL-248, routing.** Default copies to both roles, the `audience` field, mandatory notices, copy labels, saved-note pickup on join and takeover, Triage notes, reply allowance, and retirement of `coordinator_session_id`. An installed check uses actual Codex and Claude conversations.
3. **CL-126, app view.** Triage rows with orchestrator, state and counts; plans shown as Planned; Triage detail with combined messages and a composer; the ticket composer's Both, Holder only and Orchestrator only choice; no Orchestrators tab; the coordinator field removed from Project Settings.

Each step needs independent review against its captured target before it is described as available. No step launches a model, adds a grant, routes to an assistant or wakes a native conversation.
