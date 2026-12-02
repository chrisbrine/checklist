# Checklist macOS client

Phase 0c design, 1 December 2026. The owner watches the work, writes notes and
responds to decisions assigned to them. Agents manage work through MCP. The
server owns records, policy, identity and authority. See the [server plan](plan.md)
and [product boundaries](../../AGENTS.md).

## Package, bundle and transition

Start the remote SwiftUI app in phase 5C in a separate package at
`apps/macos/Package.swift`. The root Swift package still builds the legacy app
and service and supplies the 2D/3I parity harness. The working installation uses
that build until phase 10. At cutover, install the staged remote app. After the
cutover checks, retire the root app from production build entry points and keep
the legacy source for parity and rollback.

The next authorized contract edit must update the monorepo layout in
[plan.md](plan.md#monorepo-layout) and the Swift layout in
[architecture.md](architecture.md) to show the two packages from phase 5 onward
and the production bundle switch in phase 10.

- Production uses `/Applications/Checklist.app`, bundle ID `org.checklist.app`
  and executable `ChecklistApp`. The bundle also ships the signed Rust
  `Contents/MacOS/checklist` CLI and machine-host entry point. It ships no
  `ChecklistService`, embedded database driver or local database.
- Build and stage with the modular, incremental Swift build in one fixed
  remote-app workspace with its own persistent `.local/build` lane. Keep the
  root legacy build and parity harness in their existing workspaces. Stage a
  universal arm64/x86_64 Mac app and CLI. Start with the root app's macOS 14
  minimum and test the required signing-key controls on supported hardware.
- Use the existing capture, team signing, strictly verified staging and
  rollback-bundle route from `script/build_and_run.sh` and its signer guard.
  Give the new package its own stage entry point using the same signing identity
  selection and manifest checks. Sign nested CLI code before the app. Add and
  verify the signed app's device-only Keychain access and production access group.
  A team-signed production install requires a matching team-signed replacement.
- In phases 5–8, use a distinct development bundle ID, Keychain access group,
  preferences, endpoint and machine-host registration with disposable servers
  and synthetic projects.
- In phase 9, run the exact production-signed bundle with its production ID
  and entitlements on an isolated supported Mac or test account. That environment
  must have no access to the working installation, its service or store, its
  Keychain items or its host registrations. Use clean credentials, a disposable
  server and synthetic projects. Exercise owner pairing, a presence-bound signed
  write, Keychain access across relaunch and wrong-origin refusal on that bundle.
  Record the signed bundle digest reviewed by 9A and the staged digest qualified
  by 9B. Use the same digest method over the full signed bundle, including
  nested code and signed metadata, at each step.
- In phase 10, compare the installed bundle digest with the reviewed and staged
  digests before accepting the first production write. Require all three to
  match. Use that bundle for the first signed answer and agent reconnect. Preserve
  the replaced bundle and fenced source store for rollback. Before the freeze,
  explicitly resolve any existing owner implementation claims and retain their
  history, without silently converting them to agent work. Follow the phase 10
  sequence in [migration](migration.md).

## Screens and actions

Use one native window with a toggleable sidebar, a list and a nonmodal detail
pane that can overlay the list. Back returns to the previous detail and Close
restores focus to the opening row. Check both keyboard and large-text use
at 1100×740 and 900×650. Use stable project/entity IDs for selection and links.
Show loading, stale, empty, denied and missing states in place. Keep cursor paging
and manual Refresh.

### Tickets

Overview becomes **All Tickets**. A project opens **Tickets**. The project tabs
are **Tickets** and **Epics**. Search across the selected scope. Filter by status,
tags, Epic or Triage. Show Done and archived records on request. Archived
projects are browsable from a collapsed group.

Show the actual ticket status category and use the server's counts. **Active**
contains only tickets with an active status. Follow the server's list order and
expand Triage rows inline in Tickets. Show each Triage's name, current
orchestrator or Plan, and member statuses. Triage expansion never puts a
Queued or Review member into Active. Show Triage purpose, members, prior
membership and fixed batches in its detail. Joining a Triage never changes a
ticket's Epic.

```text
[Sidebar]                        [All Tickets or project]     [Search]
All Tickets                      [Tickets | Epics] [Filters] [Done / Archived]
Needs You (2)                    Active (status count)
Agents                             ▾ Release pass · orchestrator
Projects                             EX-18  Packaging  In progress
  Example                        Queued
Archived projects                  EX-21  Verify build · Release pass
[Connection status]              [Previous] [Next]
```

```text
Triage detail                     [Back] [Close]
Release pass · current orchestrator or Plan
Purpose                           Members by status
Fixed batches and prior membership
Notes and delivery                [Add Triage note]
```

Use `GET /v1/tickets` and `GET /v1/projects/{project_id}/tickets` with the
closed owner view. Use `GET /v1/projects` for project navigation. Use
`GET /v1/projects/{project_id}/triages` and
`GET /v1/projects/{project_id}/batches` for scoped detail, with the exact batch
resource on selection. Preserve list facets, counts, header-only matches and
cursor reset behavior from the [API projections](api.md#swift-ticket-history-and-inbox-projections).

### Epics

Keep the stable project grouping and one primary Epic per ticket. Open an Epic
to see its brief and member tickets. Open a member in the shared ticket detail.

```text
Example                           [Tickets | Epics] [Search]
Release tooling    12 tickets    › Release tooling · summary
Content pipeline    8 tickets      Open tickets · Done / Archived
                                  EX-18 Packaging ›
```

Use `GET /v1/projects/{project_id}/epics` and the per-project ticket view with
`epic_id`. Read effective settings, rules and taxonomy in the project info
pane. Show revision and provenance where the response supplies them.

```text
Project info                      [Back] [Close]
Identity · workspace label · archive state
Effective rules · statuses · tags · routing · retention
[Agents may change this project's rules and settings]   [Apply]
```

Use `GET /v1/projects/{project_id}/settings`, `/policy` and `/taxonomy` under
the same project path. Only the `agent_rule_changes` control is editable. Submit
that field through signed `project_settings_save` with the existing revision
preconditions and field-level auth.

### Ticket detail and file inspection

Keep status and reason, description with acceptance criteria, assignment,
prerequisites and links, active and prior attempts, health, review gates,
results/findings, exact submissions and evidence. Keep chronological history and
delivery receipts with paging. The submitted target, evidence and prior verdicts
stay inspectable when a newer target exists. Use the same notes and preview
controls from ticket, Triage and Needs You details where applicable.

```text
EX-18 · Packaging                 [Back] [Close]
In progress · holder · Triage · Epic
Brief · acceptance criteria · links
[History & notes] [Attachments] [Work & evidence]
Agent note · queued / acknowledged          [Add note]
```

```text
File or evidence                  [Back] [Close]
Name · version · source · SHA-256 · availability
[Preview] [Original] [Quick Look]
Preview or exact comparison       [Mark inspected when requested]
```

Use scoped `task_get` and `task_context` resources, `history_list`,
`relation_list` and `attachment_list`; see the [route manifest](api.md#route-manifest).
For a permitted preview or original, use `attachment_read` and release the
lease with `attachment_read_release` on completion or dismissal. Stream the
exact version via the authorized transfer origin. Check target, digest and
availability before counting an inspection. Show missing, changed, unsupported
and expired separately. Fetch only the selected representation. Use bounded
temporary files and native preview, with no persistent asset cache. Opening a
working copy externally is an explicit local action. A retained machine-local
reference can use its own verified Mac binding when available, otherwise show
that the original is on its source machine. Paths received from the server never
authorize arbitrary local file reads.

An owner sends or corrects a note through signed `message_send`. Keep Triage
notes, scoped mentions, receipt visibility, and correction and retraction
history. Require confirmation of the resolved recipient or any changed
destination. Ticket notes go to the holder and the Triage orchestrator by
default. The `audience` option narrows an ordinary note only. Preserve trusted
owner-direction provenance when explicitly selected. Show saved for pickup,
queued and acknowledged as different states. Opening a ticket never sends.

### Needs You

One inbox for owner requests, approvals and owner reviews, with an actionable
count, project and ticket links, and a view of snoozed or answered requests.
Keep requester, state and blocker context. Show the exact question/form
revision, file request, immutable review target, check instructions and
available evidence. An owner can answer partially, reply with a requested file,
ask for clarification, say they cannot do it, snooze or cancel an eligible
request. Respect the existing form's rules. For `not_checked`, record the
answer and reason and leave the required check open. A new form or target
retains the old draft, clears obsolete selections on explicit reconciliation
and requires inspection of the current target. Owner evidence and verdicts do
not confer independent agent review.

```text
Needs You (2)                     [Open | Snoozed | Answered]
Requests    EX-21  Choose a release date        ›
Approvals   Example  Approve exact machine key  ›
Reviews     EX-18  Verify submitted build       ›
```

```text
Verify submitted build            [Back] [Close]
Ticket · requester · exact target · current form revision
[Inspect evidence] [Compare exact versions] [Choose requested file]
[Pass / Changes requested / Not checked] as offered by this form
Answer and evidence notes                                [Send answer]

For a first Draft media decision
Publish ready items: [round and exact targets]          [Publish ready items]
Decision applies to: [inspected item]                    [Sign decision]
```

Use `GET /v1/workspace` with `surface=requests` for the inherited request
projection and count. Open `GET /v1/projects/{project_id}/requests/{request_id}`
and `GET /v1/projects/{project_id}/review-requests/{review_request_id}/context`
on selection. For ticket owner verification use signed `human_request_answer`
linked to the exact review request. Keep partial answer progress and use
`human_request_snooze` and `human_request_cancel` only for eligible owner
requests. Use the existing signed typed endpoints for explicit key or grant
approvals. The active count comes from the server; the old general
Your tickets count must not inflate it. Package 5E must specify any owner-only
status filter or inbox count change before implementation. Preserve the
workspace compatibility projection for existing callers.

Keep a compact exact-target media verification detail for published items that
need an owner decision and ready items in Draft rounds whose adopted types set
`review_in_draft`. Reuse the file inspector and compare view for the selected item
and its references. Show target and context revisions and the previous decision.
Keep explicit approve, changes requested, needs look and other permitted
dispositions through signed `media_decide`. Use `media_item_get`,
`media_round_header` and `media_original_read` for the item and evidence.
Package 5E owns a bounded owner-only list and count of pending media decisions
as an additive workspace projection for records without a Human Request link.
Apply the same eligibility to both the list and count.

The first owner decision in an eligible Draft round publishes the ready set
before recording the decision. This owner path works under
`agent_rule_changes=owner_only`. Use `media_publication_preview` to show exactly
which round and ready items will be published, including their targets and
prospective review bases. Identify the single inspected item that will receive
the decision. Require the inspected Draft target to be in the preview. If project
context approval is required, present the exact context and obtain a separate
signed `media_context_approve`. Refresh the preview and require confirmation of
any changed scope or basis and inspection of any changed decision target.

Use separate owner admissions, challenges, signatures and journal entries for
publication and decision. Sign `media_round_publish` with the round revision,
observed context token and each confirmed item's ID, revision, Draft target ID
and prospective `review_basis_signature`. Wait for its committed result. Read
the current published item and round. Verify that the published target came
from that publication and descends from the inspected Draft target with the
confirmed basis. Sign
`media_decide` with the current round revision, context token, manifest ID and
digest, item revision, published target ID and review basis signature. If an
inspected target or decision basis changes, refuse the pending decision and
require a new inspection. Stale publication preconditions refuse the whole
publication.

After interruption, recover the original publication receipt and resume from
the exact published target if it committed. Recheck lineage and current
decision preconditions before obtaining the decision signature. If the decision
was already sent, recover its original receipt. Show a committed publication
with a pending decision as its own state. See the inventory and the
[media routes](api.md#media).

### Agents

Agents is a watch view of actual enrolled computers and observed worker
sessions. Show a stable machine label, last verified contact and observation
quality. Expand a computer to see its sessions, then a session to see scoped
ticket attempts and claims with implementation/review phase and health. Show
the exact ticket status separately. A session can have no attached ticket, and
a computer can have no current sessions. Show current/recent history on request.
Group an unmapped retained observation under **Computer unknown**. Labels,
process sightings and timeouts confer no authority.

```text
Agents                            [All projects | Project] [Current | Recent]
Server · Connected · Receiving updates                [Connection]
▾ Mac · last verified contact
  ▾ Codex session · observed / stale / unknown
      EX-18 · implementation claim · last progress · known wait     ›
▸ Nalgrove container · last verified contact
▸ Computer unknown
```

| Source | Use |
|---|---|
| `GET /v1/service` (`service_info`), `GET /v1/orchestrator`, and connection state | Server identity, version, reported mode/availability, qualified capabilities and the authorized designation read. SSE freshness is its own state. |
| `GET /health/live` | Optional no-auth liveness probe when diagnosing a connection. Private readiness and metrics stay operator-only. A liveness response proves the process answered. |
| Proposed `GET /v1/agents` | Owner-device-only grouped machine/session/claim projection. 6B adds this exact Client pair to the manifest and wires it through the registry owner. There is no current grouped computer route. |
| `GET /v1/projects/{project_id}/sessions`, `GET /v1/projects/{project_id}/tickets/{task_id}/context` and `/health` under that ticket | Scoped session lookup and selected ticket drill-down. Health shows current-attempt and accepted-child progress, liveness and known waits separately. Avoid one request per list row. |
| `GET /v1/events` | Invalidate affected computer, session, claim, health and service projections. 6B adds an owner-installation-scoped machine change for a computer with no project link. Grant changes retire the affected display. |

For the new read, accept an optional project filter, a closed current/recent
selector, and a level of computers, sessions or ticket attempts. Default to
Current. Current uses enrollment and recorded session/claim state. A quiet
current session remains current until its recorded state changes. Recent adds
retained observations newer than the server's read time minus 7 days (168 hours),
up to that read time. History-only rows age out at the cutoff. Page computers,
then sessions for one computer, then ticket attempts for one session. Each child
page binds its parent and scope.
Use stable order with an ID tie-breaker, 25 rows by default, at most 50, and
the API's byte limit. All projects can show an eligible computer with no current
session. A project filter shows only its eligible links and excludes unrelated
machine and session metadata from both rows and counts.
Return authorized stable IDs, display labels, observation time and state,
claim phase and safe health summaries. Return counts and continuation only
for the eligible slice. Include the current issuer/scope generation in cursor
and ETag fencing as specified in the API.

For each Recent query, take the read time, rows, counts and next time-driven
expiry from one server snapshot. Find the next expiry across the eligible
projection, including changes to counts and groups beyond the returned page.
Seal the read time, cutoff, next expiry and relevant content fence in the cursor.
Continuation uses the sealed cutoff. Return `CURSOR_RESET` after relevant content
or scope changes, at the sealed expiry, or at the normal cursor lifetime,
whichever comes first. Recent's ETag and conditional-read validity cover
time-driven changes as well as record revisions. An expired projection cannot
get a 304 even when the store has seen no writes.

Return server time and the next expiry, when one exists. While Recent is open,
schedule one refresh at the earliest expiry in the visible queries, using the
server-relative interval. At expiry, discard affected pages and continuations
and reload from page one. Revalidate on foreground return or reconnect if the
deadline passed. On failure show the stale state until the read succeeds. Cancel
the refresh when leaving Recent. This refresh does not depend on an SSE event.

Include the owner machine stream coverage in bootstrap and resume. Authorize an
unlinked machine change against the owner installation and generation. Send the
permitted owner stream only a safe computer ID, revision and change kind with
no project ID. Revalidate the All Projects Agents view, or mark it dirty when
hidden. Project-filtered streams and other issuers receive no unlinked machine
details or count changes. Apply the same authorization during replay and revoke.

Never include credentials, local registered paths, process arguments, hook
payloads or raw provider logs. Never treat a missing heartbeat as confirmed
conversation closure. The owner can
open a ticket or existing Needs You decision, or open Connection. Claim,
takeover, recover, send, launch and host administration controls have no
Agents-screen affordance.

### Connection

One first-run panel and one Settings pane, with the same server and pairing
controls. Show server check, TLS failure, pairing needed, connected,
resynchronizing, credential revoked and offline as distinct conditions.

```text
Connection
Server URL   [https://checklist.nalgrove.home.arpa] [Check]
Installation identity · device status · last update
Public device-key fingerprint   [Copy]
Approved pairing code           [            ]     [Pair]
[Reauthenticate] as needed      [Use another server…]
```

Show the exact server and public key when inspecting an explicit device or
machine approval. Use the trusted approval path. Drain or reconcile pending
commands before switching where possible. Keep any unsent drafts bound to the
former installation and require an explicit rebind before reusing their text.

## Current app inventory

Reviewed the 167 Swift files under `Sources/ChecklistApp/` by feature. The
table groups controls that share a destination. A command named under
**Agents** uses the enrolled role and the published MCP catalog. Signed owner
or operator routes do not gain agent authority. See the
[interface](../interface.md), [acceptance scenarios](../acceptance.md) and
[server manifest](api.md#route-manifest).

| Current screen or action | Disposition and reason |
|---|---|
| Main sidebar, workspace windows, Navigate/View, keyboard row movement, Back/Close, Refresh, text size | **Keep** the sidebar, focus, accessibility preferences and navigation. **Drop** extra workspace windows and their reopen command for the one-window watcher. |
| Overview counts, project cards, active and queued rows, requests preview | **Merge** into All Tickets and Needs You so each count has one source. |
| New Project, folder picker, sidebar/project archive and restore | **Agents** via `project_create`, `project_edit` and `project_archive`; actual workspace binding is established on the machine. **Keep** archived project browsing. |
| Tickets and Done/Archived/Trash views, row open and key copy, search, status/tag/Epic/Triage filters | **Keep** browsing and filters. **Merge** closed views under Done / Archived with separate archive and Trash filters. |
| Sort/group layout variants and named personal views, save/update/remove/reset personal presets | **Drop** the preset editor and layout variants. Remember the session's simple filters locally. Project default views remain readable and use `project_settings_save` for agent changes. |
| New Ticket, all capture kinds, global Quick Capture, menu-bar capture, Dock/file drop, capture-created Epic, starter fields and capture draft | **Agents** via `task_create`, `epic_create`, `attachment_add`; projects and work start through the enrolled tool path. **Drop** capture surfaces and their shortcuts. |
| Bulk selection, edit status/tags/assignee/Triage/archive, preview/apply and Undo | **Agents** via `task_bulk_edit` and `task_bulk_undo`; preserve compound preconditions. |
| Inline and past Triages, Triage detail, brief/current orchestrator/member intervals, fixed batch phase/detail and notes | **Keep** the read views and owner note composer. Tickets remain in their own status sections. |
| Create/edit Triage, start/finish orchestration, add/remove members, apply status to all | **Agents** via `triage_create`, `triage_edit`, `triage_orchestrate`, `group_membership`, `triage_transition`; the atomic group guard remains on the server. Frozen batch commands remain MCP only. |
| Epics list and detail, Create Epic, rename/edit brief, member selection and move | **Keep** Epics browsing. **Agents** via `epic_create`, `epic_edit`, `epic_delete`, `group_membership`; membership edits use the stable Epic ID. |
| Ticket detail/edit, status menu, tags, assign me/worker/unassigned, reason, ready/reopen/cancel, Done | **Keep** the display and reasons. **Agents** via `task_edit`, `task_transition`, `task_complete`; the transition and claim rules own eligibility. |
| Ticket archive/unarchive/Trash/restore, optional archive cleanup | **Agents** via `task_archive`, `attachment_cleanup_preview` and the allowed `cleanup_job_cancel` or `cleanup_job_retry`; signed clear schedules use the existing explicit approval route when applicable. |
| Related tickets, duplicates, canonical redirect, prerequisites and link editor | **Keep** navigation and blocker reasons. **Agents** via `task_link` and `task_transition`; the server evaluates prerequisite gates. |
| Notes, mentions, audience, correction/retraction, delivery views, pinned owner direction | **Keep** the scoped note flow and provenance on ticket/Triage. **Merge** history and delivery details into their records. |
| Free-form attachment add/update, Finder picker, drag/paste and reference/copy controls | **Agents** via `attachment_add` and `attachment_update` for ordinary ticket files. **Merge** selection, remove/relink and exact copy/reference actions into owner forms where they request evidence. |
| Markdown/raw preview, images, Quick Look, original, compare and inspection | **Keep** the common file inspector. **Merge** comparison and inspection into exact owner request/review detail. Drop separate raw JSON and specialized standalone preview surfaces. |
| Work Sessions table, health, attempt/checkpoint history, provider readiness and conversation access | **Merge** read views into Agents, ticket work and Connection. Open an already linked conversation only on explicit selection when its verified destination is available. |
| Recover/revoke stopped work, save checkpoint, start/claim/release/submit, accept new rules, prepare continuation | **Agents** via `work_recover` or `work_takeover` subject to their distinct evidence rules, `work_checkpoint`, `work_claim`, `work_release`, `work_submit`, `policy_acknowledge`. **Drop** new general human implementation controls. Resolve actual in-flight owner work explicitly at cutover and retain its history. |
| Legacy session access allow/revoke and non-provider manual access sheets | **Drop** legacy access controls. Security approvals and revocations use only the current signed issuer/grant paths with exact authority in Connection or Needs You. |
| Use in Codex/Claude, copy instructions, choose provider, prepare reviewer | **Agents** via `codex_thread_start` or the supported native host route for authorized starts, `review_prepare` and `review_request`; no generic owner launcher in daily navigation. **Keep** 6E's narrow Codex composer fallback on a ticket after a refused, unavailable or failed native start. Owner Send remains separate. |
| Review requirements editing, enqueue/retry review, start reviewer or finish accepted ticket | **Agents** via `project_settings_save` or `task_edit` for requirements; `review_request`, `work_claim`, `review_record`, `task_complete` for execution. |
| Review targets and outcomes, findings and explicit waivers, reports, measured/test/playtest evidence | **Merge** evidence, prior targets, findings and verdicts into ticket evidence and assigned owner review. Agent waiver uses `finding_waive` only where permitted. Keep a signed owner waiver with exact finding and reason only when explicitly needed for owner decision. |
| Needs You Requests/Your tickets, dock count, answer/check/file forms, snooze, cancel, historical replies | **Keep** the request and decision flow, including snoozed work and prior responses. **Merge** owner review, approvals and assigned verification into the same inbox. **Drop** the general owner implementation list and its count. |
| Project Settings Identity/Work/Storage, icon picker, rules/pinned decisions, routing/work health, templates/defaults, archive settings, status/tag admin | **Merge** effective values into read-only Project info. **Agents** via `project_edit`, `project_icon_import`, `project_icon_clear`, `project_settings_save`, `policy_propose`/`policy_apply`, `status_create`/`status_edit`/`status_retire`, `tag_create`/`tag_edit`/`tag_retire`, and `archive_storage_settings`. **Keep** the signed `agent_rule_changes` switch. Workspace rebinds still require verified enrollment. |
| Project Activity, external file evidence and cleanup receipts | **Merge** scoped history, evidence and relevant receipts into ticket/Triage detail. Remove the independent Activity destination. |
| General Settings, local store Finder, desktop alert preferences, diagnostics export | **Merge** Connection, text size/sidebar and the actionable dock badge. **Drop** local store controls, desktop alert routing and diagnostics export from the app. Needs You works without desktop notifications. Authorized agents can use `diagnostics_summary`. |
| Installation-wide orchestrator settings | **Merge** the designation read into Agents/Connection. Use `orchestrator_designation_apply_answer` through MCP for eligible application of the exact verified owner response. Keep designation/revocation as explicit signed owner security decisions, separate from project Triages. |
| Backup alerts, retention editor, pin/prune, backup/export/restore preview, settle missing catalog, cleanup settings and jobs | **Drop** local operations panels. **Merge** genuine owner consent or missing-file requests into Needs You. **Agents** use `backup_create`, `backup_retention_get`, `backup_retention_apply_answer`, `backup_pin`, `backup_prune_preview`, `backup_prune`, `storage_missing_settle`, `cleanup_job_list`, `cleanup_job_cancel` and `cleanup_job_retry` where granted. Portable export, owner-direct retention and recovery retain their typed or operator channels. |
| Media workspace, type create/adopt/rename/retire, round draft/intake/import/publication, item/round linking, list settings | **Agents** use `media_type_create`, `media_type_adopt`, `media_type_adopt_starter`, `media_type_revise`, `media_type_retire`, `media_round_create`, `media_intake_preview`, `media_intake_revise`, `media_intake_capture`, `media_intake_confirm`, `media_round_publish`, `media_item_link_task` and `media_round_link_task` under existing workspace, policy and exact-target checks. **Drop** standalone workspace/operator menus and the app-only `media_item_create` authoring control. |
| Media comparisons, direction grid, quick review, context review, suggestions, bulk decisions, decision withdrawal | **Merge** exact-target comparison, owner disposition, the eligible first Draft decision with publication and required context approval into Needs You. **Drop** standalone grid, suggestion adoption/dismissal, bulk panels and withdrawal controls. Retain their history and signed route contracts. Owner verdicts require the trusted owner channel. |
| Media close/cancel/archive/delete, successor, send result and rework management | **Agents** use `media_round_finish`, `media_round_cancel`, `media_round_archive`, `media_round_delete`, `media_round_successor`, `media_rework_preview` and `media_rework_create` when eligible. **Drop** round administration and the app-only `media_round_send_result` control. Keep existing authority and receipts. |

Media MCP writes require an eligible enrolled worker in the selected project and
keep their method-specific state, revision and content guards. In particular,
type creation/adoption, round publication/finish/successor and rework creation
refuse under `agent_rule_changes=owner_only`. `media_rework_preview` is a scoped
read with no write authority. Before the phase 10 freeze, settle any existing
round that still needs owner-only close, successor or rework, or authorize an
explicit follow-on owner flow. Keep all decision and administration history.

The cancelled personal-assistant features stay disabled. Agents displays actual
machines and sessions, with no named assistant directory, subscription controls
or general enrollment through a provider display record.

## Live updates, recovery and memory

- Use one application SSE stream per active installation and owner scope.
  Bootstrap via `GET /v1/workspace/bootstrap`. The server returns the view
  snapshot and scoped event position together. Subscribe to `GET /v1/events`
  from that position. Resume using the last applied opaque `Last-Event-ID`.
  Never compare token strings to derive order. Deduplicate replay with the
  stable event UUID. Maintain a bounded set of the last 2,048 seen UUIDs per
  stream generation. Repeated invalidation is safe after eviction.
- Coalesce relevant changes for up to 200 ms. Mark affected offscreen
  projections dirty and revalidate visible ones. Reconcile all affected visible
  coverage before advancing the applied event ID, including a checkpoint after
  the prior contiguous changes. An optional complete status change can apply
  only at a newer revision and within its declared coverage. Partial status
  payloads never supply a Triage header or a write precondition.
- Use an ephemeral `URLSession` with the shared HTTP cache disabled. Use
  scoped `If-None-Match` on eligible conditional reads and reuse an
  unchanged projection on 304 for the same identity, generation and query. Keep
  an 8 MiB, 64-entry in-memory LRU for reusable projections. Include origin,
  server ID, incarnation, issuer, authorized scope/generation and exact query
  in the key. Charge decoded allocations and metadata. Bound any visible page
  buffers separately. Honor `no-store`: cursor-bearing active pages stay only
  in transient view state; capabilities, claim tokens, challenges, credentials
  and file grants never enter the reusable cache. Evict on scope change,
  disconnect from the selected server, reset across incarnations or revoke.
- On disconnect, mark the rendered snapshot stale and pause writes. Keep local
  drafts; resume from the cursor using backoff from 1 to 30 s with jitter while
  the app is active. The server sends a heartbeat every 15 s; after 45 s with
  no frames, reconnect. On `reset`/`CURSOR_RESET` discard affected pages and
  restart from a fresh snapshot and its watermark. On auth refusal, wait for
  successful refresh or reauthentication. Revocation hides newly unauthorized
  rows and releases their previews. Cancel in-flight reads when selection or
  identity changes. Reject old-generation responses after a reset or switch.
- Keep bounded local draft and pending-command journals per server ID,
  incarnation, owner issuer, project, entity and form/target. Secure stored
  draft content and protect any pending proof separately from view state.
  Reconcile against live revisions before considering a saved draft sendable.
  Rebind only by explicit confirmation. Journal the original admission pair
  before network send. Use the same pair for recovery and check its exact
  command or operation receipt. Never mint a replacement for an uncertain
  result. Offline composition requires no signature; sends are deliberate.
- App process physical-footprint targets are below 100 MiB steady and 180 MiB
  peak during the watcher and one bounded preview. Release evidence samples
  once per second, after a 2-minute warmup for 10 minutes, with 10,000 tickets,
  20 computers, 200 sessions, list/detail switching, SSE reconnect and a
  bounded preview. Record startup and the test peak. Measure Quick Look or
  external processes separately. Compare the app process to the app target and
  the server to its own budget. See [cache and memory](cache.md).

## Client pre-setup

### Mac app and owner pairing

On first run, fill in `https://checklist.nalgrove.home.arpa`. Use macOS normal
TLS hostname and certificate verification against the Nalgrove CA already
installed in the Mac trust store. Fleet documents split DNS at home and away.
Allow one manually entered HTTPS origin for a different installation. Reject
credentials, paths, queries and fragments in the origin field. Never silently
redirect a pairing, bearer or signed request to another origin. A failed trust
or name check returns a connection error before sending credentials.

Show the origin and confirm server ID with the operator through an independent
channel. Generate the `P-256` non-exportable Secure Enclave key with device-only
Keychain access and user presence. Show the full SHA-256 fingerprint of the
public key. The authorized operator approves that fingerprint and purpose via
the owner-only `checklist admin pair-owner` route. Existing owner devices can
approve later devices with the typed signed enrollment endpoint. The app uses
the exact approval, 10-minute one-use code and
`POST /v1/auth/owner/pair/challenge` then
`POST /v1/auth/owner/pair/finish`. Compare server identity and exact challenge
binding before signing. Keep the refresh credential only in the signed app's
Keychain access group. When owner refresh requires user presence, prompt at
reauthentication. A separately approved device transport key is required for
unattended refresh and is outside the first client release. A URL default
confers no enrollment.

For a trusted write, render the exact action and target, mint through
`POST /v1/command-admissions`, fetch `POST /v1/auth/owner/challenges`, then
sign the canonical command using the presence-bound key. The challenge expires
after 120 seconds. Send with the current typed preconditions. Use the original
receipt path after a lost reply and require fresh proof when the contract
requires it. Use single-flight token refresh and no silent fallback across
servers or issuer generations. See [auth](auth.md#owner-devices) and
[command identity](api.md#command-identity-and-recovery).

### Mac CLI, Claude Desktop, Codex and machine host

Package 5B owns the proposed `--server` origin override below. One origin is
used for CLI commands, the shim and the host in the Nalgrove deployment
profile. An arbitrary caller override cannot reuse the enrollment of another
origin. Ship the public endpoint as configuration. Ship no credentials with it.

At the authorized cutover, add or replace just the installer-managed
`checklist` entry in the selected provider configs. Preserve unrelated entries
and decline an unexpected conflicting entry for explicit resolution. Use the
absolute bundle path so GUI-launched processes need no shell PATH. Save the
previous entries to support rollback. The examples are templates, pending
checks with the pinned providers.

Claude Desktop uses user `~/Library/Application Support/Claude/claude_desktop_config.json`:

```json
{
  "mcpServers": {
    "checklist": {
      "command": "/Applications/Checklist.app/Contents/MacOS/checklist",
      "args": ["--server", "https://checklist.nalgrove.home.arpa", "mcp"]
    }
  }
}
```

Codex uses its active user config, normally `~/.codex/config.toml`:

```toml
[mcp_servers.checklist]
command = "/Applications/Checklist.app/Contents/MacOS/checklist"
args = ["--server", "https://checklist.nalgrove.home.arpa", "mcp"]
```

Sources checked 1 December 2026. [MCP SDK Claude Desktop configuration](https://py.sdk.modelcontextprotocol.io/get-started/real-host/).
[Codex MCP configuration](https://learn.chatgpt.com/docs/extend/mcp?surface=cli#configure-with-configtoml).

Install the separately enrolled machine host in the authorized Mac user
session using a dedicated LaunchAgent and the signed binary. Use outbound
HTTPS and the Nalgrove system trust roots. Start with exact fingerprint,
provider and workspace approval at `POST /v1/auth/machines/enrollments`. Pair
through `/v1/auth/machines/pair/challenge` and `/v1/auth/machines/pair`. Keep
credentials in the trusted broker. Bind its peer-checked Unix channel to the
exact provider conversation using the process and filesystem isolation in
[auth](auth.md#machines-and-sessions). Machine approval, owner device pairing
and agent enrollment are distinct. No native grant comes from the config. If isolation
or attestation fails, the shim reports the limited state and grants no work
authority. Stdio is local MCP JSON-RPC; the shim forwards typed calls via
Streamable HTTP to `/mcp`. Diagnostics go to stderr. The host leases only its
own delivery work; route-specific wake/relay rules still require 6C
qualification. No automatic provider model starts follow from setup.

### Nalgrove agent containers

Phase 8 adds the pinned, verified Linux `checklist` binary to the Fleet
agent image at `/usr/local/bin/checklist`. Install the public Nalgrove CA
certificate, or mount the approved trust bundle and select it through the
transport. Verify hostname and TLS against Caddy on 443. No direct database or
object-store access. Keep private keys and rotating credentials in the
isolated machine broker. Agents receive only the authorized native session
channel after provider and workspace checks. Shared mount access grants
nothing.

For phase 8 use a disposable `checklist-qualification` stack with a separately
tagged, pinned candidate image. Copy the entry below into that stack's own
`shared/mcp.json` and mount its own `shared/` at `/shared:ro`. Use a dedicated
qualification broker, machine enrollment and separate disposable Claude Code
and Codex profiles. Keep the working mount, broker and profiles out of the
qualification stack. Fleet's entrypoint reads `/shared/mcp.json` at startup and
registers Claude Code entries and generates Codex TOML. Qualify both generated
entries against the pinned versions. See Fleet's `entrypoint.sh` and
`agent.compose.yml`.

Approve the qualification broker's independently verified machine fingerprint
and exact scope. An authorized operator enters the one-use code in an
authenticated broker-admin session via private, no-echo input. Pass it directly
to the broker over a peer-checked local channel accessible only to authorized
administration. Keep it in broker memory for the bound HTTPS challenge and finish,
then discard it. Keep it out of launch configs, mounts, environment variables,
process arguments and logs. Pairing requires that protected input path.

```json
{
  "mcpServers": {
    "checklist": {
      "type": "stdio",
      "command": "/usr/local/bin/checklist",
      "args": ["--server", "https://checklist.nalgrove.home.arpa", "mcp"]
    }
  }
}
```

Deploy the exact Client routes through Caddy; auth is provided by Checklist
without an Authelia redirect. Private hooks keep the separate authenticated
ingress. Phase 8 tests the TLS chain from both Mac and disposable containers,
allowed and denied scope, real stdio tool discovery, and an authorized
synthetic claim and submit. Missing broker or scope fails closed. During the
approved phase 10 rollout, back up the existing `checklist` entry or record its
absence before activating the qualified entry in Fleet's working
`stacks/ai-agents/shared/mcp.json`. On rollback restore that entry or its prior
absence, preserve unrelated entries, and restart the affected containers in the
approved window so the entrypoint regenerates both provider profiles. Verify the
previous provider discovery state. See the
[deployment boundary](architecture.md#network-route-and-log-boundary) and the
[app package gates](work-breakdown.md#macos-app-packages).
