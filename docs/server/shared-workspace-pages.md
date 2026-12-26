# Shared workspace pages

**Share Agents, Activity, Overview and Project Info. Keep the Settings editors, Storage and Media administration native for good.** Put the information people need to follow work on every screen. Open the existing trusted controls from the desktop when someone needs to make a change.

This is the decision and implementation plan for CL-901 "Audit owner usage, design shared Overview/Activity/Agents/Settings/Storage contract, and split CL-865" and CL-865 "Bring Overview, Activity, Agents, project settings, storage and the rare media sheets to the shared version". The child tickets below are proposals. Agent evaluation follows the 26 December 2026 direction. It does not represent an owner vote, release approval or permission to retire a page.

## What the owner used

This audit covers retained server records across **all projects and installation scope** on Nalgrove with the read-only [diagnostic command](../../skills/checklist/references/diagnose.md). The cutoff was **26 December 2026 at 10:54 AM MST** in Vancouver, excluded. The 30 days start on 26 November and the four weeks on 28 November at that same local time, included. Only aggregate counts and operation kinds left the database.

### Successful commands

Each cell is **owner / agent**. Dated columns agree across the two windows and also equal the all-time counts for verified current principals. All time includes the identifiable imported command receipts in addition to current records. The last column shows the imported portion alone. A zero means no matching *retained, attributable* receipt. The event check below matters wherever old receipts lack dates or methods.

| Area | Four weeks | 30 days | All time | Of which imported |
| --- | ---: | ---: | ---: | ---: |
| Agents roster, Received and message reads | Unmeasured | Unmeasured | Unmeasured | — |
| Activity timeline | Unmeasured | Unmeasured | Unmeasured | — |
| Overview and its groups | Unmeasured | Unmeasured | Unmeasured | — |
| Project Info | Unmeasured | Unmeasured | Unmeasured | — |
| Project Settings edits, including policy and taxonomy | 0 / 10 | 0 / 10 | 0 / 14 | 0 / 4 |
| Storage, backup and cleanup, including previews | 2 / 19 | 2 / 19 | 2 / 80 | 0 / 61 |
| Media administration, including previews | 0 / 71 | 0 / 71 | 15 / 667 | 15 / 596 |

Reading the four pages leaves no distinct page-open command or event in this history. There were zero matching visit kinds in either window or all time. Refreshes, searches, previews served by GET, and local actions such as choosing a folder cannot be counted. A note, machine approval or background refresh cannot establish which screen someone visited. The case for moving these reads rests on the work they expose and the duplicate interfaces they replace. There is no measured daily visit rate.

| Method or operation | 30 days, owner / agent | All time, owner / agent |
| --- | ---: | ---: |
| `project_edit` | 0 / 1 | 0 / 1 |
| `project_settings_save` | 0 / 0 | 0 / 4 |
| `policy_apply` | 0 / 2 | 0 / 2 |
| `status_create`, `status_edit` | 0 / 2, 0 / 1 | 0 / 2, 0 / 1 |
| `tag_create` | 0 / 4 | 0 / 4 |
| Other Settings commands including icon, archive, policy proposal, retirement and reordering | 0 / 0 | 0 / 0 |
| `backup_create` | 1 / 7 | 1 / 64 |
| `backup_prune_preview`, `backup_prune` | 1 / 0, 0 / 0 | 1 / 0, 0 / 0 |
| `backup_incomplete_preview`, `backup_incomplete_retire` | 0 / 2, 0 / 0 | 0 / 5, 0 / 1 |
| `cleanup_job_retry` | 0 / 10 | 0 / 10 |
| Other Storage commands including dismiss, settle, export, restore, retention, pin, policy and cancel | 0 / 0 | 0 / 0 |
| `media_type_create`, `media_type_adopt` | 0 / 1, 0 / 1 | 0 / 1, 0 / 2 |
| Starter, revise, retire and restore type | 0 / 0 | 0 / 0 |
| `media_round_create` | 0 / 10 | 0 / 10 |
| Manual item creation and item or round ticket links | 0 / 0 | 0 / 0 |
| `media_intake_preview`, `media_intake_revise` | 0 / 9, 0 / 8 | 0 / 139, 0 / 8 |
| `media_intake_confirm`, `media_intake_capture` | 0 / 9, 0 / 9 | 0 / 139, 0 / 145 |
| `media_publication_preview`, `media_round_publish` | 0 / 0, 0 / 9 | 8 / 0, 6 / 47 |
| `media_context_approve`, `media_context_reconcile` | 0 / 0, 0 / 0 | 1 / 0, 0 / 0 |
| `media_bulk_prepare`, `media_bulk_apply` | 0 / 0 | 0 / 0 |
| Close (`media_round_finish`), `media_round_cancel` | 0 / 0, 0 / 10 | 0 / 40, 0 / 10 |
| `media_round_archive`, `media_round_delete` | 0 / 3, 0 / 2 | 0 / 3, 0 / 122 |
| `media_round_successor` | 0 / 0 | 0 / 1 |
| `media_rework_create` and `media_round_send_result` | 0 / 0 | 0 / 0 |

Project creation sits outside edits (0 / 4 dated commands). Shared upload operations do not identify an icon or an intake sheet. Keep ordinary Media suggestions (65 recent agent successes), item decisions and withdrawals outside administration. The owner created one backup and previewed a prune. The preview removed nothing. A further 216 recent and 303 all-time successful backup creation receipts had neither owner nor session attribution and are excluded. Excluding the named preview methods leaves **1 / 17** Storage and **0 / 62** Media commands in 30 days.

### Dated events as an independent check

These are event rows, **never added to commands**. One action can emit multiple events, no event or a later redaction. Older history also survives without a typed receipt. The agent column includes historical session attribution as described below.

| Event kind | Four weeks, owner / agent | 30 days, owner / agent | All time, owner / agent |
| --- | ---: | ---: | ---: |
| `project_updated` | 0 / 1 | 0 / 1 | 5 / 6 |
| `project_settings_saved` | 0 / 1 | 0 / 1 | 1 / 18 |
| `policy_proposed`, `policy_updated` | 0 / 0, 0 / 2 | 0 / 0, 0 / 2 | 2 / 0, 6 / 5 |
| `project_icon_imported`, `status_remapped` | 0 / 0, 0 / 0 | 0 / 0, 0 / 0 | 0 / 6, 0 / 9 |
| `status_updated`, `tag_updated` | 0 / 3, 0 / 4 | 0 / 3, 0 / 4 | 0 / 7, 0 / 20 |
| `archive_storage_settings_changed` | 0 / 0 | 0 / 0 | 1 / 0 |
| `backup_created` | 1 / 10 | 1 / 12 | 1 / 85 |
| `backup_missing_attachment_attention_dismissed` | 1 / 0 | 1 / 0 | 1 / 0 |
| `backup_pruned`, `backup_retention_answer_applied` | 0 / 0, 0 / 0 | 0 / 0, 0 / 0 | 0 / 1, 0 / 1 |
| `storage_managed_file_loss_settled`, `archive_cleanup_retry_queued` | 0 / 54, 0 / 10 | 0 / 54, 0 / 10 | 0 / 54, 0 / 10 |
| `media_type_create`, `media_type_adopt` | 0 / 1, 0 / 1 | 0 / 1, 0 / 1 | 0 / 1, 0 / 2 |
| `media_type_adopt_starter`, `media_type_revise` | 0 / 0, 0 / 0 | 0 / 0, 0 / 0 | 0 / 1, 0 / 1 |
| `media_round_create`, `media_round_publish` | 0 / 8, 0 / 7 | 0 / 8, 0 / 7 | 0 / 8, 0 / 7 |
| Intake preview, revise, confirm, capture | 0 / 27 | 0 / 27 | 0 / 27 |
| `media_context_approve` | 0 / 0 | 0 / 0 | 1 / 0 |
| `media_round_cancel`, `media_round_archive` | 0 / 8, 0 / 3 | 0 / 8, 0 / 3 | 0 / 8, 0 / 3 |
| `media_round_delete`, older `media_round_deleted` | 0 / 2, 0 / 0 | 0 / 2, 0 / 114 | 0 / 2, 0 / 124 |
| Ordinary `media_decide`, outside this split | 0 / 0 | 7 / 0 | 373 / 0 |

The older app records an owner dismissal within four weeks and earlier project and policy changes. The seven recent decision events show why item review deserves a different treatment from running rounds. They do not identify bulk operations. Unattributed or service activity includes **228** backup creation events and **235** prune events in 30 days. Calling those owner clicks would reverse the Storage recommendation.

### How to repeat the count

1. Use `diagnose.sh db-inspect` on the primary. Group in SQL by method or event kind and actor class. Never return individual actors, identifiers, proofs, command results, forms, event payloads or message text. Keep undated records out of both rolling windows.
2. Count each `checklist.commands` primary key once, by `admitted_at`, with `receipt_kind = 'command'` and `semantic_committed` true. This retains committed expired receipts and excludes pending, failed and secondary error rows. Match `checklist.owner_proofs` by principal, command ID (proof UUID as text), incarnation and action equal to method. Check the proof kind and deduplicate before joining. All 31 matches were owner-device proofs, zero browser proofs. The other 29 were 23 machine enrollments, three issuer revocations and three answers. The 26 machine actions are direct evidence for keeping native administration easy to reach from Agents.
3. Collapse `checklist.issuer_bindings` by principal to a single unambiguous kind, retaining historical bindings. Count `agent_session`, never machines or browser readers, as current agents. All 48,139 successful current agent receipts and all 31 signed owner receipts fall inside four weeks. Separately group `checklist.events` by `occurred_at` and kind, joining `owner_proof_id` to the proof challenge or the actor to the binding. Count only one class per row.
4. For otherwise unbound history, use the frozen [caller construction](../../Sources/ChecklistService/main.swift) and [principal format](../../Sources/ChecklistCore/Models.swift). Match the exact native app owner constant. A generic owner suffix would also count [automatic storage work](../../Sources/ChecklistCore/DoneEvidenceBackup.swift). Classify a colon followed by a terminal UUID as **historical session evidence**, a proxy without current issuer verification. Keep other records separate. All 860 successful imported app receipts and 70,060 session receipts lack admission dates. Of these, 662 and 38,818 respectively also lack methods. Report identifiable all-time lower bounds and use dated events to cover gaps. Never infer zero historical use from a missing receipt.

## What is worth moving

The Waves 1–3 planning record in CL-899 "Design shared Needs You UI, host/read contract, and parallel ticket split (CL-863)" and CL-900 "Design shared Tickets, Epics, and Triages UI, host/read contract, and parallel ticket split (CL-864)" reports **17,978 source lines and 11,253 test lines** across 11 tickets. Use the round's approximate Media benchmark of **3,600 source lines per 1,000 Swift lines** and show tests separately at the measured ratio (11,253 ÷ 17,978). These rounded scenarios compare the cost of a full rewrite. They cannot predict hours or savings. Media included a player, server reads, host and trusted input. Reuse the existing reader, native services and tests before budgeting any comparable build.

| Area and function map | Swift lines | Comparable source + tests | Engineering decision |
| --- | ---: | ---: | --- |
| Agents, including the roster under Overview | 2,919 | 10,508 + 6,578 | **Move reads.** The browser already draws the roster and Received. One implementation can show who has work, where it runs and which notes arrived on all three platforms. Keep existing send and machine controls. |
| Activity, 72–73 | 355 | 1,278 + 800 | **Move.** A small timeline answers what changed without opening each ticket. The main cost risk is filtering events correctly. |
| Overview excluding the roster, 67–71 | 1,223 | 4,403 + 2,756 | **Move.** One cross-project starting point for requests, quiet work, recovery and reviews. Server counts avoid a second set of rules. |
| Project Info | 156 | 562 + 352 | **Move reads.** Both clients already present the brief, policy and taxonomy. Extend that page with display facts the reader is allowed to see. |
| Project Settings, 162–184 | 2,746 | 9,886 + 6,188 | **Keep editors native.** Zero recent signed edits and ten agent changes. The read benefit is in Info. One existing editor already handles authority, revisions, icons and folders. |
| Storage, 190–201 | 2,077 | 7,477 + 4,680 | **Keep native.** One creation, a preview and evidence of a dismissed alert justify a direct path from the warning. The catalog and restore controls are installation-wide. No browser equivalent to consolidate. |
| Rare Media sheets, 208–217, 225–226, 229–236 | 2,666 | 9,598 + 6,007 | **Keep administration native.** Agents handle the recent intake and lifecycle traffic. Preserve all owner controls, including historical publication and context workflows. The shared review page already offers the entry points. |

Source counts come from the [active Mac client](../../apps/macos/Sources/ChecklistApp). The 2,902 lines in Overview include 1,679 in its Agents subdirectory, alongside 1,240 in the separate Agents directory. Count that work once. The 2,666 lines are the administration subset recorded in CL-860 within the 4,997-line Media folder. The **4,653** lines of read surfaces compare to about **16,751 source + 10,485 test** lines. Porting the other **7,489** would add exposure of about **26,960 + 16,875** lines with no second editor to retire. Even halving that estimate would leave about 21,900 lines to build and maintain. Neither group is a deletion target.

## One workspace, four reads

Use the existing [design tokens, layouts and accessibility rules](shared-ui-design.md). Keep a single title and project selector, one quiet Refresh control and the page's own search or filter. The host supplies navigation when `chrome` is `host`. A project name links to its tickets. The selected project's Info and Activity are one action away. Keep Tickets and Epics as the existing work tabs. Overview, Activity and Agents are direct workspace destinations. Preserve the native Overview, Refresh, Back and text-size commands.

| Width at normal scale | Reading order and behavior |
| --- | --- |
| At least 73.3 rem | Named places, main list, detail beside it on selection. No empty inspector. Overview uses two columns in reading order. |
| 48 to under 73.3 rem | Icon rail and a single flowing list. Detail replaces the list with Back. Keep scope and search in place. |
| Under 48 rem, down to 320 CSS px | One pane, Places menu, wrapping labels, trailing counts, stacked detail. No clipped actions or sideways scrolling. Preserve safe areas. |

Use `--bench` behind a flat `--sheet`, hairlines between rows, `--ink` for names and tabular counts, `--ink-2` for supporting facts and `--accent` for links and selection. Put a word and shape beside a state color. Keep revision numbers, proof details and long explanations behind Details. Never repeat the heading in the first row. Show a real zero, a quiet loading indicator for a pending read, and an inline explanation with Retry for a failed read.

Use landmarks, a skip link, ordered headings, real buttons and links, visible `--focus`, selected and expanded states and one polite results announcement. Support Tab, disclosure arrows, Return, Escape and Back without stealing editing keys. Give controls at least 24 px targets and 44 px for touch. Keep heading focus on entry and return it to the invoking row on Back. Passive changes preserve selection, expanded groups, scroll anchor and focus by project and stable item. If a row vanishes, focus its nearest surviving neighbor or section heading. Support forced colors, reduced motion, light and dark, 200% browser zoom and 180% desktop text.

The following budgets start from the visible page and count pointer activations. Measure scrolling separately and include it in end-to-end comparisons. Never save a click by bypassing confirmation.

### Agents

- Group by project, then computer. Show the current work beside each session, with provider, verified role, state and last contact. Show current rows immediately where available. Expand a collapsed computer once. **Show quiet agents** is one toggle. Keep ended history distinct in the compatible session list. Silence alone never ends a session.
- One press on a session opens **Current work** and **Received** together. One press on a work row goes to the scoped ticket or Triage. Current work can open the existing list filtered by actual session. Show claims, review and orchestration separately from a stated role or note. Under Details distinguish verified, reported and unknown computer, platform, environment and observation. Show native delivery proof, verified launch with MCP pickup or diagnostics only where provided. No links from reported locations.
- Group Received by project and ticket, including **No ticket**. Collapse Done and canceled threads under History and restore them on reopen. One press shows the exact full plain text. Keep repeated deliveries separate. Show sender, recorded origin, kind, time, purpose, requested action, expected reply, transport state and acknowledgment. Saved, queued, relayed, failed, fenced, uncertain and acknowledged have different meanings. Reading never acknowledges.
- Keep the existing eligible **Send note** destination. On desktop open the native composer, optionally prefilled from an open group. Preserve the draft against installation, exact project, session generation and optional ticket. Recheck membership, recipient and open ticket before sending. A changed destination requires explicit reselection. Show the exact recipient receipt. Retain the existing gated browser composer. Machine access, rename and revocation always open trusted controls for a verified target. Start and Open in T3 stay off.

### Activity

Show **N matching** above one newest-first timeline. Each row gives a readable kind, project, relative time with exact local time on demand and selectable reason when supplied. No second inspector is required to see the reason. Search kind or reason in place. Previous, Next, Refresh and Retry each take one press. A new event while reading older pages offers **Show latest** without moving the current page. Keep the original snapshot until activation. Link only where the server supplied an authorized destination.

### Overview

1. Lead with **Owner requests** and the first three previews. Show project and ticket key once. One press opens the read-only title, instructions and state. **Open Needs You** opens the exact request, or the list from the heading. Answering belongs to Needs You.
2. Show compact project links with server counts, including empty projects. One press goes to the project. **Show all projects** opens the paged list. Give **Ready for review** and **Ready for pickup** independent totals and direct ticket links.
3. **Working now** groups Active work, Stale checkpoints and Recovery or blocked. Show the attempt phase, handler, wait or last checkpoint when permitted. Deduplicate the working preview by scoped ticket with active work. Keep every group's own rows and total, including a blocked ticket with no active attempt. Never sum groups into another badge.
4. Group the latest review outcomes by project with verdict, ticket and time. Finish with **Completed since your last visit** and a visible cutoff. Each **Show all** opens a focused page in one press. Keep Previous, Next, Back and the original selection. Offer **Clear** only for a nonempty complete digest or on its last focused page.
5. Search replaces the groups with matching requests and a paged ticket list by status. Debounce for 220 ms, reset paging on scope or query change, cancel old reads and restore the digest on clearing search. Keep the ticket preview available on a compatible older desktop server without the attention groups.

### Project Info

Open with the verified icon or symbol, name, key prefix if supplied, state, brief and pinned decisions. Put effective rules, required gates, providers by role, batch policy, overrides, statuses and tags below. Preserve order, labels, category and retired state when provided. Details can show origin, revision, workspace label and cleanup rules on the authorized desktop. Show each part independently if a neighboring read fails. One press on **Project settings** opens the native editor for this project. Keep the trusted rule control reachable even though it currently lives in [Project Info](../../apps/macos/Sources/ChecklistApp/ProjectInfo/ProjectRule.swift). No page toggle, writable policy object or file picker.

## Read and host contract

### Existing reads and proposed routes

The [owner API](api.md), [browser reader](web-client.md) and [desktop host](shared-mac-web.md) have different data boundaries. Today the owner dispatcher accepts [workspace surfaces](../../server/crates/checklist-api-identity/src/owner_workspace.rs). In contrast, the [browser path matcher](../../server/crates/checklist-wire/src/protocol/mod.rs), [query validator](../../server/crates/checklist-wire/src/protocol/query.rs) and [web route table](../../apps/web/routes.js) classify `/v1/workspace` as Needs You and allow only `surface=requests` there. The current Mac [embedded reader](../../apps/macos/Sources/ChecklistSharedWeb/DesktopProtocol.swift) is restricted to its Media view. None is a general proxy.

Use the following **GET** contracts. Braces denote one validated path segment. `p` is a canonical `p1_` selector on the browser route. On native owner routes the host maps its own verified selection to the service project ID. No browser traffic may select an owner handler or the private `/v1/owner/web` prefix.

| Surface | Public reader | Trusted desktop adapter |
| --- | --- | --- |
| Agents | Reuse `/v1/agents/roster` with optional `project_id,include_quiet,limit,cursor` and `/v1/agents` with `project_id,machine_id,include_ended,limit,cursor`. Require `agents_read`. | Use grouped `/v1/agents/roster` (25 projects by default) and `/v1/agents/{s}/overview` with selected project, work and first Received page in one snapshot. Retain native compatibility reads through `/v1/agents`. |
| Received | Reuse `/v1/agents/{s}/received` with `project_id,limit,cursor` or only `project_id,message_id`. Check the exact recipient and project under `agents_read`. | Same owner path via the paired client. Use scoped delivery identity separately from message identity. Page or fetch one authorized plain-text message. |
| Activity | **New** `/v1/workspace/activity` with optional `project_id,text,limit,cursor`. Require `ticket_detail_read` and `events_read`. | `/v1/workspace?surface=activity` with the same optional arguments. Retain the older project-only history fallback below. |
| Overview groups | **New** `/v1/workspace/overview` with required `surface` and optional `project_id,since,limit,cursor` as constrained below. Require `tickets_read` and additionally `ticket_detail_read` for attempts and verdicts. | `/v1/workspace?surface=overview` and the eight focused surfaces through the owner reader. |
| Overview summary | **New** `/v1/workspace/overview/summary` with optional `project_id,text,limit,cursor`. Require `tickets_read` for the ticket slice and `needs_you_read` for the request slice. | Existing `/v1/tickets` or `/v1/projects/{project}/tickets` with `WatchQuery` view surface `overview`, facets enabled, limit 25, optional text and cursor. |
| Request preview | Existing `/v1/projects/{p}/requests/{r}` under `needs_you_read`. | The matching owner request read. Project only the preview. |
| Project Info | Reuse `/v1/projects/{p}`, `/v1/projects/{p}/policy` and `/v1/projects/{p}/taxonomy`, no query, under `projects_read`. | Use the equivalent authorized display reads. Merge only allowlisted facts from the existing native project and settings snapshots. Never forward the settings document. |

For the new summary, authorize each slice independently, returning only eligible projects and fields. A ticket-only reader gets no request preview or request count. A request-only reader gets no ticket list, ticket match count or protected ticket data. A narrow scope must not test for hidden strings through search. Return an explicit unavailable state for a refused slice. Require at least one eligible slice.

Every public read also requires a current `projects_read` grant in each included project. A missing capability cannot be repaired by guessing a route or requesting a larger scope. On an explicit forbidden project refuse the read. For aggregate views filter eligible projects **before** joining, ranking, searching, computing counts, building validators or issuing cursors. Keep a restricted section unavailable if its complete scope is unavailable, or label the exact smaller scope. Never leak the excluded count. Equal authorized scopes, search and cutoff must yield identical rows and counts on each platform.

- **Agents.** Reuse [roster and Received](../../server/crates/checklist-store-project-access/src/browser/rich/agents.rs), [the browser view](../../apps/web/agents-view.js) and [native selection model](../../apps/macos/Sources/ChecklistApp/Agents/AgentsModel.swift). The current browser returns computer summaries and paged sessions. Native returns nested project records. Normalize after validating project, computer, session and recipient. Retain each delivery's row ID. Use the server's current-work or verified-contact-within-two-hours rule for the grouped roster, with quiet optional and ended, closed and revoked excluded. Keep `include_ended` separate from `include_quiet`. For parity reuse the grouped projection for eligible linked computers and checked work fields in a versioned browser roster response. Keep old clients on their current shape. Select the extended display with the closed optional `view=work` parameter on the roster and session GETs, validated at every layer. Resolve ticket work only with ticket access and orchestration only with allowed Triage access. Omit unverified links, personal paths, private conversation IDs and issuer details. Desktop-only proof and management stay in the host. Where a field cannot be projected, show its absence honestly. A partial roster cannot be passed off as parity.
- **Activity.** Reuse [the timeline query](../../server/crates/checklist-store-owner-service/src/owner_inbox/activity.sql) with scope-specific visibility applied first. Native covers active grants by default and can select a granted archived project. The browser can aggregate only events already visible through its [ticket history](../../server/crates/checklist-store-project-access/src/browser/rich/requests/history.rs) predicate, including ticket visibility. Never forward session, conversation, installation or otherwise private events. Label this subset **Ticket activity** when coverage differs. Do not call the stream an event history. Match trimmed text case-insensitively against kind, kind with spaces for underscores, and the authorized reason. Search only text the channel may reveal. Return ID, project, kind (128 characters), time and optional `data.reason` (256 characters), ordered by event time then internal sequence descending. Keep sequence, head, floor and retention epoch private. Bind the page to the initial head and reset on changed coverage or retention. Only an unsupported first owner read (`400 INVALID_INPUT`) may fall back to `/v1/projects/{project}/history?entity=project&limit=50`. Require a project, label oldest-first record history and page-local kind search, and omit a global total. Never fall back on an authorization failure.
- **Info.** Keep [three independent loads](../../apps/web/info-page.js) and the [Info renderer](../../apps/web/project-view.js) separate from Epic and Media rendering. Reuse `decodeProjectDetail`, `decodePolicy` and `decodeTaxonomy`. Validate every part against the same selection. Preserve each part's own revision. Revalidate a changed part before combining it with another snapshot. Artwork uses existing exact version and digest authorizations. A failed icon falls back to the symbol and name.

### Counts are a server contract

Use the same [Overview predicates and rank order](../../server/crates/checklist-store-owner-service/src/owner_inbox/overview.sql), [group limits](../../server/crates/checklist-store-owner-service/src/owner_inbox/overview.rs) and [summary projection](../../server/crates/checklist-store-project-service/src/projects/ticket_page/projection.rs). The first read returns `workspace_version=1`, `surface=overview` and `groups`. No cursor or limit there. A group's own page has `workspace_version,surface,rows,total,has_more,next_cursor,previous_cursor`. Validate the surface, nonnegative exact total, unique scoped rows and equivalence of `has_more` and a nonempty next cursor. Apply this page shape to Activity too. A focused read starts at page one with limit 50. Never feed a five-row preview cursor into a 50-row read. Preserve the server order, including tie breaks. Every focused total is the full matching count.

| Display | Authoritative value and initial rows |
| --- | --- |
| Project count | `project_counts`, 20 projects. Match `id = project_id`. Show each `ticket_count`, including zero. The group total counts projects. Exclude purged, trashed, archived, done, completed and canceled tickets according to the server. Use the same value wherever a project count is repeated. |
| Ready for pickup or review | `needs_pickup` and `needs_review`, five each. Server eligibility includes readiness, dependencies, active attempt, verification, supersession and blocking requests. Pickup excludes human work. Review needs a queued non-human gate on the current manifest and no pending policy change. |
| Work health | `needs_active`, `needs_quiet` and `needs_recovery`, five each. Recovery takes priority over quiet, then active. Respect waits, accepted-child progress, current attention and the server's 30-minute quiet rule. A held claim alone never makes an Active ticket. Do not classify with a browser clock. |
| Latest results | `recent_reviews`, 12 rows from at most the latest three per project. Key by project and review, link by task. |
| Completion digest | `completed_since`, 20 rows. Include still-completed tickets strictly newer than `since` under the service predicate. Do not apply the project-card archive filter to this group. |
| Owner requests | `tickets_page.overview_request_count` and `overview_requests`. Match open states using the service exclusions, including absent state as empty. Search title, ticket key and project name with the service matcher. Take the first three by private insertion order. Return only display identity, title, state, project label and ticket key. |
| Search results | `tickets_page.matched_count` and the ordered `tasks`, with original previous and next cursors. Omit Triage units. Never count loaded rows as matches. |
| Needs You in the sidebar | The host's primary unfiltered `owner_inbox.actionable_count`, independent of the local search, project picker and digest. Consume the equivalent scoped count from the Needs You implementation. Today's browser `open_count` is for its own request list. It cannot stand in for the native global badge. Keep a request-only count explicitly labeled or omit the badge until equivalent coverage is available. |

A useful parity fixture has two visible projects with seven and zero open tickets, a hidden third project, four open-state requests of which one is snoozed, no other actionable items and one matching ticket for a search. Expect project total two, card counts seven and zero, Owner requests four with three previews, Needs You three and the searched ticket count one. Search must leave the global badge alone. After revoking the first project, neither its count nor a preview may remain in memory.

Keep the initial and focused digest cutoff fixed, formatted as an ISO instant with a trailing `Z`. Only the combined read and `completed_since` take `since`. It is required for the latter. Follow [OverviewDigest](../../apps/macos/Sources/ChecklistApp/Overview/OverviewProjection.swift) and [visit handling](../../apps/macos/Sources/ChecklistApp/Overview/OverviewView.swift). Scope by installation, account and project or All. Start at the earlier of the saved baseline and entry time, defaulting to 24 hours before entry. Record entry time monotonically only after the initial digest is complete with no next page. Clear advances to now and reloads. A failed or partial read must not advance it. Reuse the native preference on desktop. Use a session-memory baseline in the browser and identify first use as **Last 24 hours**. No new persistent browser history.

### Shared display records

Keep the read shapes small enough to compare directly in fixtures. Existing owner envelopes are translated in the host. Validate new public projections in Wasm before constructing rows.

| Record | Authorized display fields |
| --- | --- |
| Computer and session | Scoped computer ID, display label, name source and session count. Page sessions by project and computer. Each session carries scoped ID, provider, label, lifecycle, observation and optional time. In the work view add server activity state, verified role and optional stated role. Current work contains kind, scoped target, key, title, state, role and since. Bound work to the authorized ticket or Triage summaries. Follow a server cursor on overflow. |
| Received | Project, session, unique delivery row, message and optional ticket, sender label, origin, time, kind, receipt state and optional acknowledgment time, purpose, action, reply state, preview and truncation flag. Resolve a thread's closed state from fresh authorized status. If unavailable, keep history read-only. |
| Group ticket | Scoped ID, display key, title, revision, status identity, category and name, readiness and optional completion time. An allowed work detail adds phase, bounded session label, provider, state, last checkpoint and resource wait. Keep raw attempt authority and private identity out of the page. |
| Verdict | Scoped review ID, ticket target, key, title, verdict and time. Show a permitted display label only. |
| Summary | Use the `tickets_page` field names above for search and request slices. An unauthorized slice has an explicit unavailable state and no values. Reuse the existing typed ticket summary and reduce the request preview to the listed fields before delivery. |

Each browser Activity page is one filtered window. Set the cursor from the last emitted row when the byte limit shortens a page. On desktop, use the existing unmodified owner cursors behind opaque handles. Never splice browser and owner offsets. The first page for each group is independently refreshable. If any scope changes during a read, discard that generation.

### Boundary, paging and live changes

1. Share one manifest-pinned build of JS, CSS and `checklist-web-core`. Which reads and destinations appear depends on advertised capabilities, never the user agent. Use narrow operations for roster, sessions, Received, message, Activity, Overview groups, summary, request preview and the three Info parts. Validate view, protocol version, generation, request number, operation, fields and selected project before dispatch. Accept only one reply per request. A host maps displayed opaque handles to current authorized reads and destinations. Never accept a command, URL, local path, header, credential or arbitrary script. Keep service cursors inside the desktop host.
2. On web use the same-origin gateway with the exact route, method and query allowlists at edge, gateway, service and Wasm. New routes need their own read kinds, private route coverage and negative tests. Bind the new summary to `projects_read` plus explicit per-slice grants. The three new paths do not widen `surface=requests` or ticket filters. Use the current primary snapshot, grant generations, store incarnation and reader session. Batch per page. Do not fetch each ticket or each project in a loop. A new projection that cannot be expressed within existing visibility stays unavailable until separately reviewed.
3. Browser envelopes use `data` and `schema_version=1` for new projections. Retain existing typed envelopes on reused routes. Adapters validate scope, version, discriminant, required fields, canonical IDs, duplicates, row count, total and cursor consistency. Use lossless decimal strings for revisions, versions and counts in JS. Render user content only as text. Cap at 2,048 active browser projects, 1–50 rows per page, 4,000 UTF-8 search bytes without NUL, 16 KiB targets, 4,096-byte opaque cursors, 4 MiB JSON, 256 KiB roster or Received pages and 4 MiB for a selected plain-text message. Reject unknown, duplicate or cross-surface parameters. A page that cannot fit a unit returns `RESULT_TOO_LARGE`. Keep the 15-second end-to-end read deadline.
4. Keep workspace snapshots, request previews and full messages `no-store` without validator reuse. Existing cacheable reads retain the bounded in-memory cache and exact strong validators after live authority checks. No shared disk cache. Bind cursors to channel, scope, normalized query, surface, limit, sort, grant generation and snapshot. On `CURSOR_RESET` drop affected pages and validators and reload once from the start. Other failures keep their actual meaning.
5. Use one existing reconciled event stream per connection. Changes to projects, tickets, attempts, checkpoints, waits, reviews, requests, sessions, messages, delivery, history, taxonomy and policy invalidate their visible dependents. Refresh affected groups and badges together. A timed health boundary needs a scoped revalidation even without a new event. Coalesce changes, invalidate hidden pages and advance the applied frontier only after current reads succeed. On a gap rebootstrap before resuming. Restore selection by identity after reconnect. Ignore late results.
6. On archive, drop active-only rows and recompute totals. Only authorized explicit archived reads survive on desktop. Never expose an archived project through an active-only browser selector. On grant loss cancel reads, close affected details and sheets, purge stale rows, handles, counters and previews, then reconcile the remaining scope. Optional `CAPABILITY_FORBIDDEN` clears the affected read. Session loss or core 401/403 clears all protected data and subscriptions. A temporary failure shows stale state and bounded retry. Never switch to broader authority to recover.

## Native controls and the boundary around them

Keep every service in [the permanent native list](shared-mac-web.md#stays-native-for-good). Connection, pairing, credentials, trust recovery, General Settings, version, session help, diagnostics export, designation and revocation must work even with a broken page bundle. Keep desktop alerts, permissions, exact target routing, dismissal and Dock badge, Quick Capture, menu bar, global shortcut, clipboard files, Finder and Dock drops, window lifecycle, menus, accessibility integration and quit protection. Keep the signed CLI, machine host, machine approvals, verified workspace binding, local references, upload and download verification, Quick Look, Open in, Show in Finder, folder exports and rollback. Native owns reads, the event stream, draft storage, the round desk, journal, key and signing on desktop.

**One invitation to open a sheet never constitutes consent to submit it.** On Mac verify the signed manifest, exact top document and origin, current WKWebView, main frame, navigation generation, installation and grant. Advertise only destinations valid for this view. Map a view-local handle to the exact displayed target. Re-read before presentation and again before commit. Reject a stale revision, selection, grant, preview, manifest or file version. Discard the confirmation, keep the draft and explain what changed. Never silently retarget it. The host constructs the canonical command from its own state. Use its real native input, explicit confirmations, durable journal and one admission. A second press or lost response reconciles the original result, including accepted operations. A reload never sends.

On Windows the target is a signed host with a closed, locally intercepted WebView2 origin, the same display protocol, verified top-level source and generation, no network fallback or host objects. Use native focus, input and device-bound keys. Advertise reads only until that adapter is independently qualified. Windows browsers use the ordinary web reader within existing rights. A missing desktop action stays unavailable.

The browser gets **zero additional write authority**. Only the existing gated `human_request_answer`, `human_request_snooze`, `human_request_cancel` and `message_send` paths retain their current grants, same-origin and CSRF checks. No arbitrary POST, signing bridge, service credentials, path, shell invocation, machine grant, review credit or desktop admin operation. Hide unavailable desktop actions on the web. No disabled imitation of an editor.

### Project Settings

Keep one [native settings sheet](../../apps/macos/Sources/ChecklistApp/ProjectSettings/ProjectSettingsSheet.swift) with its current project, tabs, Done, receipt and recovery. Returning from a sheet refreshes only affected parts and restores focus.

| Map rows | Preserve and prove |
| --- | --- |
| 162–168 | Identity, name and future key prefix, symbol and accent. Show verified art in Info, picker and sidebar. Native chooses, normalizes, reserves, uploads, commits and clears an image. Recheck project revision and exact bytes. |
| 169–171 | Workspace label and verified folder selection or rebind, New Project and copyable setup instructions. Creating a record binds no folder. Keep archived browsing and ticket access through the existing workspace. Confirm archive or restore for the exact project and observed revision. |
| 172–175, 177–180 | Brief and applicable pins, workflow presets, provider routing by role, review and owner gates, evidence rules, per-kind overrides, batch mode, acceptance templates, capture defaults, starter hints, layout, alerts and health threshold. Bind proposal, digest, revision and mode to future attempts or active checkpoints. Discard an obsolete preview. |
| 176 | Only the trusted app can change `agent_rule_changes`. Re-read `/v1/projects/{project}/settings`, compare installation, identity, previous rule and revision, then confirm and send `project_settings_save` with the observed `expected_revision`. Never let an ordinary edit change this switch. |
| 181–184 | Add, edit, color, order and retire statuses and tags. Preserve category and exact row revisions. Preview affected tickets, require a valid replacement and the exact `expected_task_revisions` map when remapping. Reject changes since preview. |
| 185–189 | General Settings, alerts, redacted diagnostics, installation authority and Finder remain entirely native. No shared settings root. |

### Storage and backups

Keep installation Storage in General Settings and project policy in the Storage tab. The existing [Storage client](../../apps/macos/Sources/ChecklistApp/Storage/StorageClient.swift) owns revalidation and [backup selection](../../apps/macos/Sources/ChecklistApp/Storage/BackupSelection.swift). For methods without `expected_revision`, keep the documented guard on the exact snapshot, prior value or digest.

| Map rows | Preserve and prove |
| --- | --- |
| 190–191 | Last verified backup and rehearsal, automation, next run, retained bytes and failure state. The Needs You warning opens the existing affected ticket, request or note. Dismiss only the exact current failure after confirmation. Retain its history. |
| 192–193 | Reload the exact catalog row before confirmed missing-file settlement and keep its loss receipt. Confirm backup creation, track operation progress, and display the final verified result. |
| 194–195 | Export only verified data into the owner-selected folder. Restore preview uses a verified server backup. Recheck backup identity and manifest digest, confirm and prepare an isolated restored copy. No arbitrary Finder import or live replacement. |
| 196–198 | Reload and compare prior retention count, explain a reduction, then confirm. Keep pin, unpin, protected copies and incomplete catalogs distinct. Preview prune or retirement, confirm the exact eligible set and `preview_sha256`. Protect the newest verified copy. Retiring historical protection requires a separate fresh prune preview. |
| 199–201 | Archive thresholds, preset and budget, scheduled evidence deletion and purge settings. Match project scope, entity tag, project and settings revisions. Show receipts, job status, cancel, retry and Undo archive for the exact eligible ticket or job. Keep detail links in their original destination. |

### Rare Media sheets

Use one **Options** menu. The existing [sheet dispatcher](../../apps/macos/Sources/ChecklistSharedWeb/MediaSheet.swift) resolves displayed round and item against host state. Recheck state, type eligibility, selected item and project after asynchronous reads. Keep the [whole-round review design](shared-ui-design.md#media-review-the-page), item decisions, inspection and trusted native strip intact. Menu selection never performs a decision.

| Map rows | Preserve and prove |
| --- | --- |
| 208–210 | Native type creation, adoption of a reviewed revision, starter, rename, retire, restore and retired history. Validate the exact type and revision. |
| 211 | Keep round selection, state, paging and refresh on the existing shared review page. |
| 212–213 | Native Draft creation, item addition and scoped ticket search and links for item or round. Resolve the exact project, round and target again before linking. |
| 214–216 | Native Finder selection, filename mapping, pasted lines and TSV preview, resume, group and slot edits, skip, freeze, confirm and capture remaining rows. Preserve intake revision, file identity and transfer state. |
| 217 | Preview the verified ready set and publish only that exact manifest after fresh validation. |
| 225–226 | Trusted context or direction approval, keep pinned or migrate with reason, current attention set and observed context. Require renewed inspection when the target changes. |
| 229–230 | Exact item, group or all-matching selection, selection preview and chunk journal. Respect pending item edits. Resume unsent chunks, retry only failures and retain per-item receipts. |
| 231–233 | Close only after pending, stale and missing-follow-up checks pass. Confirm cancellation and deletion with a reason, preserve archive and retained-original access, and fetch the deletion receipt. |
| 234–236 | Validate the successor manifest and carried decisions, preview rework against the selected Epic and exact decisions, create or reuse tickets, and send results only to verified linked destinations. Display delivery evidence separately from acknowledgment. |

Keep the existing native protection tests, including settled presentation, exact inspected target, trusted activation, single consumption, revocation, crash recovery and replay. No authority comes from a page's display assertion.

## Parallel tickets for CL-865

Start **1 (Shared Agents and Activity)** and **2 (Shared Overview and Project Info)** together, with the read contract above as the fixture boundary. Hand out the following children separately. The letters identify tasks that can proceed concurrently within a page pair. Use the current native pages as the reference until each switch passes. No new editor or administrative browser API is warranted.

The table gives **planning allowances** in thousands of source + test lines. The full-port comparisons for 1 and 2 are 11.8 + 7.4 and 5.0 + 3.1 respectively. The smaller allowances assume reuse of the current web roster and Info, existing SQL, desktop readers and native sheets. Re-estimate after the first real adapter. Report actual additions, test cost, review fixes and remaining native code separately.

Paths below use `W` for `apps/web/`, `R` for `server/crates/` and `M` for `apps/macos/`. Proposed web modules stay flat to satisfy the closed asset manifest. Each prefix includes its own tests. Files listed as new are proposed paths. Changes outside the listed files go to the named integration owner.

| Child ticket title | Exclusive files and route responsibility | Exit proof | Source + tests |
| --- | --- | --- | ---: |
| **1A · Shared Agents and Activity reads** | `R/checklist-store-project-access/src/browser/rich/agents.rs` and new `workspace_activity.rs` and `workspace_activity.sql` beside it, `R/checklist-wire/src/protocol/dto/workspace_people.rs`, `R/checklist-web-core/src/workspace_people.rs`, `R/checklist-difftest/tests/workspace_people.rs`. Own roster/session display and Received validation, plus only the new Activity GET. | Scope and visibility fixtures, quiet versus ended, receipt identity, event cutoff, count, search and paging. | 2.0 + 1.4 |
| **1B · Shared Agents and Activity pages** | `W/agents-view.js`, `W/workspace-agents*` and `W/workspace-activity*` for views, styles, read builders and tests. Consume 1A via typed fixtures. | Both pages, full message, retry, grouping, linked destinations, focus and live updates. No composer implementation. | 1.6 + 1.1 |
| **1C · Open Agents and Activity in the desktop host** | New `M/Sources/ChecklistApp/Agents/SharedAgents*.swift`, `M/Sources/ChecklistApp/Activity/SharedActivity*.swift`, `M/Tests/ChecklistSharedWebTests/People*.swift`. Adapt existing owner routes and expose two independent switch entries. | Native parity for both pages, compatibility reads, selection, exact composer and computer control handoffs, denied forged opens. | 1.3 + 0.9 |
| **2A · Shared Overview counts and search** | New `R/checklist-store-project-access/src/browser/rich/workspace_overview*.rs` and `workspace_overview*.sql` there, `R/checklist-wire/src/protocol/dto/workspace_overview.rs`, `R/checklist-web-core/src/workspace_overview.rs`, `R/checklist-difftest/tests/workspace_overview.rs`. Own only Overview groups and summary GETs. Reuse owner predicates through narrow helpers. | Differential tests for every group, preview, authorization, previous/next and digest. No change to Tickets or Needs You query semantics. | 1.9 + 1.3 |
| **2B · Shared Overview and Project Info pages** | `W/info-page.js`, new `W/workspace-overview*` and `W/workspace-info*`. Import the current `infoView`, or extract it through the integration owner. Own the group, summary and Info builders. | All 67–71 actions, scoped preview, matched count, search and digest, independent Info failures and accessible keyboard paths. | 1.5 + 0.9 |
| **2C · Open Overview and Project Info in the desktop host** | New `M/Sources/ChecklistApp/Overview/SharedOverview*.swift`, `M/Sources/ChecklistApp/ProjectInfo/SharedInfo*.swift` and `M/Tests/ChecklistSharedWebTests/Summary*.swift`. Adapt Overview, summary and Info reads, visit preference and typed destinations. | Two switch entries, multiwindow baseline, exact counts and request or ticket handoff. No policy mutation. | 1.0 + 0.7 |
| **3 · Preserve the trusted Project Settings handoff** | `M/Sources/ChecklistApp/ProjectInfo/NativeSettingsDestination.swift` and `M/Tests/ChecklistProjectSettingsTests/SharedEntry*.swift`. Only the native destination and tests for 162–189. | From Info, open the correct project and trusted rule control. Prove guarded loss, change and cancellation paths without a second editor. | 0.2 + 0.5 |
| **4 · Verify native Storage and Media administration from shared pages** | New `M/Tests/ChecklistStorageSettingsTests/SharedEntry*.swift` and `M/Tests/ChecklistSharedWebTests/AdminEntry*.swift`. Test existing Storage, failure and Media destinations, including all sheet options. | Prove rows 190–201 and the Media rows above. Reuse passing native cases and exercise changed entry points. No new command or shared administration sheet. | 0 + 0.6 |
| **J · Register and qualify the four workspace pages** | Sole owner of the registration list below. Publish ports first, then connect each accepted pair independently. | Same build digest, route denials, real reads, native switches and comparative measurements. | 0.9 + 0.7 |

### File ownership at the joins

- **J alone** registers shared files in a short coordinated window. In W these are `app.js`, `main.js`, `main-pane.js`, `list-page.js`, `project-view.js`, `routes.js`, `navigation.js`, `layout.js`, `style.css`, `events.js`, `host.js` and `testing/edge.js` as needed. Put workspace-specific code in `workspace-pages.js`. Keep each feature's imports, actions and route builders in its own module.
- In R, J registers the closed paths and DTOs in `checklist-wire/src/protocol/{mod.rs,query.rs,dto.rs}`, `checklist-api-identity/src/browser/{routes.rs,reads.rs,owner_web.rs}`, `checklist-store-project-access/src/browser/rich.rs` and `rich/{pages.rs,page_fence.rs,validator.rs}`, the gateway's `checklist-web-gateway/src/admission.rs` and `checklist-web-core/src/{lib.rs,rich.rs}`. J owns shared event and SQL catalog registration, any common helper extraction, API and web documentation, and the matching Fleet `stacks/checklist/web-active.caddy.tmpl` allowlist change through its own reviewed release path. Exercise both positive and negative edge matches before enabling reads. No external edit or deployment is part of this design.
- In M, J owns `Package.swift`, `Sources/ChecklistApp/App/` navigation and the `Sources/ChecklistSharedWeb/` entry, document, switch, event and transport registration. Expose one injected read interface implemented in the page's own module. Keep Swift target dependencies acyclic. Add a small separate target if needed for the module limit. No feature worker edits a shared registry or generated catalog. Publish the minimal registrations with working handlers and tests, never dead stubs. Run common file changes through one designated integrator across all three plans. Serialize only those files against the other plans, so parallel workers have disjoint writes.
- CL-863 "Answer requests, approvals and reviews on a shared Needs You page on the Mac" owns the inbox projection, unfiltered badge source, warning rendering, request forms, approvals and sends. CL-864 "Work with tickets, Epics and Triages on shared pages on the Mac: lists, details and the daily changes" owns ticket lists, detail, filters, history, groups, edits, note and file flows. Pass only typed destinations for a project, scoped ticket, Triage, actual assignee, request, agent, failure or permitted native sheet. Never implement their views or write handlers here. Route to the existing destination while its replacement is unavailable.
- All feature workers can begin with fixed synthetic responses. Keep all unqualified pages behind their own switches. The independent installed evaluation for CL-862 "Let the owner compare the shared Media review page with the native one, and get a yes or no for the rest" determines rollout. 1B and 1C qualify against 1A, 2B and 2C against 2A. The Settings entry test uses 2C. Storage and Media checks use the existing destinations and the agreed host callbacks. J connects and tests each ready page without waiting for unrelated pages. Passing pages complete independently. Register each real dependency only where completion requires it.

## What qualifies a page

1. A separate reviewer exercises every relevant [function-map row](shared-mac-web-functions.md), including the later Agents additions. Record row, fixture, native result, shared result, screen or receipt, regression and verdict. Preserve a one-press Shared or Native choice per page and per window. Verify rollback after a crash, an unreadable bundle and an offline launch. Retiring any fallback is a separate decision under the existing stop rules.
2. Compare the same scripted service, permissions and time on native and shared. Cover zero and 21 projects, repeated IDs across projects, 2,048 live projects, 51 rows, 1,500 tickets, hidden and revoked projects and one explicitly archived scope. Test an empty project, blocked or quiet work, accepted-child progress, an overdue wait, a non-active claimed ticket, three versus four reviews per project, snoozed requests, a missing state, an exact cutoff tie and a multi-page digest. Assert exact rows, targets, totals and order on every page. Include a case where requests, actionable items, open tickets and visible rows all differ.
3. Exercise a session with no computer, quiet, ended and revoked sessions, an unacknowledged relay, repeated deliveries, a closed and reopened ticket and a ticket-free note. Hold an old response through a project change, inject 100 changes, disconnect, reset cursors, reconnect, switch views and revoke a grant in flight. Check focus, scroll, pending drafts and zero data outside the new scope. Test malformed, duplicate, crossed and oversized parameters, forged handles, frames and every unadvertised verb.
4. For **each signed action reached**, compare canonical native arguments, change the observed revision or evidence before confirmation and demand refusal. Lose the reply, press again, restart and verify one effect, one reconciled receipt and the same draft. Run against disposable fixtures. Preserve the native Media security suite and signed action timings.
5. Use [the measurement contract](shared-mac-web.md#measurement-contract) on the same hardware and data. Ten paired cold and warm trials must keep median and p95 first usable content, search and live reconciliation within native + 250 ms, p95 scroll interval within one refresh, CPU within +0.25 core and peak simultaneous RSS including helpers within +200 MiB. Record settled memory after closing and require no press-to-record regression. Exercise keyboard, VoiceOver, zoom, touch and narrow layouts on the real engines. Record WebView2 and Narrator separately when available. Never infer Windows qualification from Mac or Chromium.
6. Run affected web, Swift, Rust, route and [SQL plan checks](../agents/code-quality-limits.md#sql-plan-build-guard-cl-691) on warm trees. Report differences before passes. Do not enable a page with an unexplained missing function, count mismatch, authority leak or unresolved performance regression.
