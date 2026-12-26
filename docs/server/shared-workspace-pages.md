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

The Media review pass recorded **17,978 source lines and 11,253 test lines** across 11 tickets. The [CL-899 recount](shared-needs-you.md#measured-cost-of-media-review) gives 17,911 source lines and the [CL-900 recount and pass record](shared-tickets-design.md#what-the-first-page-has-cost) give 17,883 and 17,978. File classification explains the difference. Use the pass ratio (11,253 ÷ 17,978) for tests and the round's approximate **3,600 source lines per 1,000 Swift lines**. These scenarios compare full ports. Media included a player, server reads, host and trusted input. Reuse existing readers, services and tests before estimating time.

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

### Agents

```text
Agents                         All projects v    Show quiet [ ]   Refresh
---------------------------------------------------------------------------
Project A                              | Session 1              Send note
  v Computer 1                         | Current work
    > Session 1   Reviewing   A-7      |   A-7    Review         Open
      Session 2   Working    A-9       | Received
  > Computer 2               2 active  |   A-7    2 notes
Project B                              |     Latest note         Delivered
  > Computer 3               1 active  |   No ticket
                                       | > History
```

- Group by project, then computer. Show the current work beside each session, with provider, verified role, state and last contact. Show current rows immediately where available. Expand a collapsed computer once. **Show quiet agents** is one toggle. Keep ended history distinct in the compatible session list. Silence alone never ends a session.
- One press on a session opens **Current work** and **Received** together. One press on a work row goes to the scoped ticket or Triage. Current work can open the existing list filtered by actual session. Show claims, review and orchestration separately from a stated role or note. Under Details distinguish verified, reported and unknown computer, platform, environment and observation. Show native delivery proof, verified launch with MCP pickup or diagnostics only where provided. No links from reported locations.
- Group Received by project and ticket, including **No ticket**. Collapse Done and canceled threads under History and restore them on reopen. One press shows the exact full plain text. Keep repeated deliveries separate. Show sender, recorded origin, kind, time, purpose, requested action, expected reply, transport state and acknowledgment. Saved, queued, relayed, failed, fenced, uncertain and acknowledged have different meanings. Reading never acknowledges.
- Keep the existing eligible **Send note** destination. On desktop open the native composer, optionally prefilled from an open group. Preserve the draft against installation, exact project, session generation and optional ticket. Recheck membership, recipient and open ticket before sending. A changed destination requires explicit reselection. Show the exact recipient receipt. Retain the existing gated browser composer. Machine access, rename and revocation always open trusted controls for a verified target. Start and Open in T3 stay off.

### Activity

Show **N matching** above one newest-first timeline. Each row gives a readable kind, project, relative time with exact local time on demand and selectable reason when supplied. No second inspector is required to see the reason. Search kind or reason in place. Previous, Next, Refresh and Retry each take one press. A new event while reading older pages offers **Show latest** without moving the current page. Keep the original snapshot until activation. Link only where the server supplied an authorized destination.

### Overview

```text
Overview                      All projects v       Search...       Refresh
---------------------------------------------------------------------------
Owner requests   4                                         Open Needs You
  Project A   A-3    Choose an option                                  >
  Project B   B-8    Check a result                                    >
  Project A   A-6    Answer a question                                 >
---------------------------------------------------------------------------
Working now                          | Projects                 Show all 8
  Recovery 1   Quiet 2   Active 6    |   Project A                      7
  A-7   Blocked   Waiting for input  |   Project B                      4
  B-2   Quiet     Last update 45m    |   ...
  A-9   Active    Reviewing          | Ready for review  2   Pickup  6
---------------------------------------------------------------------------
Latest results           Show all 7  | Completed since 9 AM     Show all 5
  A-5   Passed             10m ago   |   B-4   Completed          18m ago
```

1. Give **Owner requests** the full width and the first three previews. One press opens title, instructions and state. **Open Needs You** opens that request, or the list from the heading. Answer there. Collapse an empty section to a single zero line.
2. Show up to **five** project links with counts including zeros. **Ready for review** and **Ready for pickup** are count buttons. Each opens its own list with direct ticket links.
3. Under **Working now** put three count buttons above **one** list of at most **three** tickets. Walk recovery or blocked, quiet, then active in server order. Keep the first occurrence of each (project, ticket), even with no active attempt. Show state and the most useful wait, handler or checkpoint. Never add the totals. Open a group's full list in place of the summary.
4. Show up to **three** latest results by project and **three** completions with the cutoff. Keep one set of displayed ticket keys across the three ticket lists. Skip repeats in previews only. A request remains a distinct action. Keep each verdict and all group memberships in the focused lists. This caps the initial summary at **17 rows** across the whole page, including the requests. At narrow widths keep this reading order.
5. Offer **Show all** whenever any row is hidden by clipping, deduplication or paging, even with no next cursor. Start the focused list at its first row. Preserve Back, Previous, Next and selection. Offer **Clear** only after the entire nonempty digest is displayed or its last focused page is reached.
6. Search replaces the groups with matching requests and a paged ticket list by status. Debounce for 220 ms, reset paging on scope or query change, cancel old reads and restore the digest on clearing search.

### Project Info

Open with the verified icon or symbol, name, key prefix if supplied, state, brief and pinned decisions. Put effective rules, required gates, providers by role, batch policy, overrides, statuses and tags below. Preserve order, labels, category and retired state when provided. Details can show origin, revision, workspace label and cleanup rules on the authorized desktop. Show each part independently if a neighboring read fails. One press on **Project settings** opens the native editor for this project. Keep the trusted rule control reachable even though it currently lives in [Project Info](../../apps/macos/Sources/ChecklistApp/ProjectInfo/ProjectRule.swift). No page toggle, writable policy object or file picker.

### Everyday actions

Count presses from the stated view with visible controls, excluding typing and scrolling. The native column follows the [summary](../../apps/macos/Sources/ChecklistApp/Overview/OverviewSummarySections.swift), [work groups](../../apps/macos/Sources/ChecklistApp/Overview/OverviewInsightsSections.swift) and [session panel](../../apps/macos/Sources/ChecklistApp/Agents/AgentsSection.swift). Check these budgets on the installed pages and measure scrolling separately.

| Start and destination | Native | Shared |
| --- | ---: | ---: |
| Overview to a project in the first five | 1 | 1 |
| Overview request row through preview to Needs You | 2 | 2 |
| Overview to the sixth project when all six fit the native preview | 1 | 2 |
| Agents to a visible session's work and notes | 1 | 1 |
| Selected session to the full text of a visible note | 1 | 1 |
| Project Info to Project Settings on desktop | 1 | 1 |

The sixth project costs one extra press for a shorter page. A ticket behind a count button likewise takes two presses. Never shorten a confirmation.

## Read and host contract

### One path per read

Follow [Needs You](shared-needs-you.md#reads) and [Tickets](shared-tickets-design.md#read-contract). The [browser reader](web-client.md) calls the gateway. The desktop uses [NativeProjection](../../apps/macos/Sources/ChecklistSharedWeb/NativeProjection.swift) to prefix the **same GET path and query** with `/v1/owner/web`, e.g. `/v1/owner/web/v1/workspace/activity`. Both receive the **same JSON contract** from one server statement and decoder per read. The existing full-message response is plain text on both. Swift validates scope and masks cursors. It never builds a second projection, joins native replies or rewrites a selector to a raw ID.

Use one [registration](../../server/crates/checklist-api-identity/src/browser/routes.rs) for both paths. Keep [ReadPath](../../server/crates/checklist-wire/src/protocol/mod.rs), [ReadQuery](../../server/crates/checklist-wire/src/protocol/query.rs), [page routes](../../apps/web/routes.js), edge and surface allowlists closed. The public edge refuses the private prefix. Keep `/v1/workspace?surface=requests` unchanged. [Native workspace reads](../../server/crates/checklist-api-identity/src/owner_workspace.rs) are the comparison source for the native page. Native sheets retain their [owner API](api.md). If a server lacks a new read, offer Native for that page and keep compatible web reads. Never substitute an owner route or retry a denial with more rights.

| Surface | Path and permitted query | Additional right and result |
| --- | --- | --- |
| Agents | `/v1/agents/roster` with optional `project_id,include_quiet,limit,cursor` and `/v1/agents` with `project_id,machine_id,include_ended,limit,cursor`. Add optional `view=work` to each | `agents_read`. Keep old rows by default. Opt in to grouped work |
| Received | `/v1/agents/{s}/received` with `project_id,limit,cursor` or only `project_id,message_id` | `agents_read`. Recheck the recipient, delivery and project |
| Activity | New `/v1/workspace/activity` with optional `project_id,text,limit,cursor` | `ticket_detail_read` and `events_read` |
| Overview | New `/v1/workspace/overview` with required `surface` and optional `project_id,since,limit,cursor` as below | `tickets_read`, also `ticket_detail_read` for attempts and verdicts |
| Summary | New `/v1/workspace/overview/summary` with optional `project_id,text,limit,cursor` | `tickets_read` for tickets, `needs_you_read` for requests. At least one required. Default ticket limit 25 |
| Request preview | `/v1/projects/{p}/requests/{r}`, no query | `needs_you_read`. Use the CL-863 detail. Display only title, instructions and state |
| Project Info | `/v1/projects/{p}`, `/v1/projects/{p}/policy` and `/v1/projects/{p}/taxonomy` | `projects_read`. Keep default replies. For extra display facts opt in on the project GET only with `view=info`, mutually exclusive with CL-864's `more=1` |

Require `projects_read` throughout. Each path variable is one validated segment. Both `p` and `project_id` use the canonical `p1_` selector. The server derives audience from authentication. Apply its project, row and field visibility **before** search, joins, ranking, totals, validators and cursors. Refuse a forbidden explicit project. For aggregates scope each slice separately. Mark a denied slice unavailable with no values or excluded count. A ticket-only reader learns nothing about requests, a request-only reader nothing about ticket matches. No hidden-text search. Test equal scopes for identical results and wider owner access only where authorized.

- **Agents.** Reuse [roster and Received](../../server/crates/checklist-store-project-access/src/browser/rich/agents.rs), [web rows](../../apps/web/agents-view.js) and [selection rules](../../apps/macos/Sources/ChecklistApp/Agents/AgentsModel.swift). Work view includes current work or verified contact within two hours. Include quiet sessions on request. Exclude closed, ended and revoked sessions. Keep ended history separate. Include permitted unlinked sessions under Unknown computer. Resolve work only with ticket or Triage access. Keep delivery IDs distinct. Omit private paths, conversation IDs, issuer details and unverified links. Desktop management stays native.
- **Activity.** Reuse [timeline ordering](../../server/crates/checklist-store-owner-service/src/owner_inbox/activity.sql). Owner scope follows the native visibility predicate. Browser scope uses [ticket history visibility](../../server/crates/checklist-store-project-access/src/browser/rich/requests/history.rs) and the label **Ticket activity**. Exclude private events. Match trimmed text case-insensitively on kind, kind with underscores replaced by spaces and visible reason only. Sort by time and private sequence descending. Freeze the first head and reset on changed coverage or retention. Keep sequence, head, floor and retention epoch private.
- **Info.** Keep [independent loads](../../apps/web/info-page.js) and the [Info renderer](../../apps/web/project-view.js). Reuse `decodeProjectDetail`, `decodePolicy` and `decodeTaxonomy`. Check project and per-part revision before combining. The server includes only authorized display facts in the extended DTO. No raw settings, paths or policy editor. Require exact version and digest for artwork or show the symbol.

### Counts are a server contract

Use the same [Overview predicates and rank order](../../server/crates/checklist-store-owner-service/src/owner_inbox/overview.sql), [group limits](../../server/crates/checklist-store-owner-service/src/owner_inbox/overview.rs) and [summary projection](../../server/crates/checklist-store-project-service/src/projects/ticket_page/projection.rs). The first read returns `workspace_version=1`, `surface=overview` and `groups`. No cursor or limit there. A group's own page has `workspace_version,surface,rows,total,has_more,next_cursor,previous_cursor`. Validate the surface, nonnegative exact total, unique scoped rows and equivalence of `has_more` and a nonempty next cursor. Apply this page shape to Activity too. A focused read starts at page one with limit 50. Never feed a five-row preview cursor into a 50-row read. Preserve the server order, including tie breaks. Every focused total is the full matching count.

| Display | Authoritative value and server batch before display limits |
| --- | --- |
| Project count | `project_counts`, 20 projects. Match `id = project_id`. Show each `ticket_count`, including zero. The group total counts projects. Exclude purged, trashed, archived, done, completed and canceled tickets according to the server. Use the same value wherever a project count is repeated. |
| Ready for pickup or review | `needs_pickup` and `needs_review`, five each. Server eligibility includes readiness, dependencies, active attempt, verification, supersession and blocking requests. Pickup excludes human work. Review needs a queued non-human gate on the current manifest and no pending policy change. |
| Work health | `needs_active`, `needs_quiet` and `needs_recovery`, five each. Recovery takes priority over quiet, then active. Respect waits, accepted-child progress, current attention and the server's 30-minute quiet rule. A held claim alone never makes an Active ticket. Do not classify with a browser clock. |
| Latest results | `recent_reviews`, 12 rows from at most the latest three per project. Key by project and review, link by task. |
| Completion digest | `completed_since`, 20 rows. Include still-completed tickets strictly newer than `since` under the service predicate. Do not apply the project-card archive filter to this group. |
| Owner requests | `tickets_page.overview_request_count` and `overview_requests`. Apply the service exclusions to the required state. Search title, ticket key and project name with the service matcher. Take the first three by private insertion order. Return only display identity, title, state, project label and ticket key. |
| Search results | `tickets_page.matched_count` and the ordered `tasks`, with original previous and next cursors. Omit Triage units. Never count loaded rows as matches. |
| Needs You in the sidebar | Use CL-863 A's [unfiltered count](shared-needs-you.md#one-rule-for-the-count), `open_count` from the global request list with no project or search. Match native `owner_inbox.actionable_count` for the same owner scope and snapshot. Keep browser exclusions. Until coverage matches, label a narrower count or omit it. Never substitute the Overview request total, the current search or loaded rows. |

A useful parity fixture has two visible projects with seven and zero open tickets, a hidden third project, four open-state requests of which one is snoozed, no other actionable items and one matching ticket for a search. Expect project total two, card counts seven and zero, Owner requests four with three previews, Needs You three and the searched ticket count one. Search must leave the global badge alone. After revoking the first project, neither its count nor a preview may remain in memory.

Keep the initial and focused digest cutoff fixed, formatted as an ISO instant with a trailing `Z`. Only the combined read and `completed_since` take `since`. It is required for the latter. Follow [OverviewDigest](../../apps/macos/Sources/ChecklistApp/Overview/OverviewProjection.swift) and [visit handling](../../apps/macos/Sources/ChecklistApp/Overview/OverviewView.swift). Scope by installation, account and project or All. Start at the earlier of the saved baseline and entry time, defaulting to 24 hours before entry. Preserve the monotonic entry time rule with one safeguard for smaller previews. Advance only after the entire initial digest is displayed with no next page and visible count equal to total. A fourth completion hidden locally must survive the next visit even when all four were fetched. In a longer digest use explicit Clear at the end to advance to now and reload. Never advance on failure or a partial view. Reuse the native preference on desktop. Use a session-memory baseline in the browser and identify first use as **Last 24 hours**. No new persistent browser history.

### Four surfaces in one desktop host

Implement the [CL-863 C surface](shared-needs-you.md#several-pages-several-projects) just as [CL-864 does](shared-tickets-design.md#one-more-surface-no-second-host). The interface is `package` and open to registration from another module. One `DesktopHost`, one web view per window, one generation. Each registered surface has **closed** reads, fields and operations.

| Surface | Projects and start | Reads and reply names | Files and operations | Changes that matter |
| --- | --- | --- | --- | --- |
| Agents | Window or selected project, optional computer and session | Roster, sessions, Received and selected text. Computer, Agent, Received and work fields below | No files. Open ticket, Triage, assignee list, composer or verified computer controls | Projects, machines, sessions, work, messages and delivery |
| Activity | Window or selected project, latest page | Activity page and event fields below | No files. Open an authorized project or ticket | Projects, history, visibility and retention |
| Overview | Window or selected project, digest or focused group | Groups, summary and CL-863 RequestDetail. Use the group and summary fields below | No files. Open project, ticket or inbox. Request local digest clear | Projects, tickets, attempts, waits, reviews, requests and timed health boundaries |
| Project Info | One selected project, start at brief | Project, Policy, Taxonomy and Info fields below | Only the displayed icon by exact version and digest. Open project, settings or rule sheet | Project, icon, policy and taxonomy |

Window scope is host-selected, at most 2,048 active projects. A link never chooses grants. Refuse a whole reply for any foreign row, unknown field including nested names, wrong version or crossed selection. Remove a revoked project immediately, restart for the remainder and close on loss of the final grant. Mask `next_cursor` and `previous_cursor` at every depth with handles bound to the view, generation, read, scope and query. Refuse reuse across lists before transport. Keep the native event stream and file services.

Use existing `place`, `open_project` and `open_ticket` operations and the typed CL-864 destinations. Resolve each displayed target again in the host. An external launch or viewer requires fresh trusted input. `openInbox` takes project, kind and ID for an exact request. The header opens the list. `native_sheet` accepts only the advertised destination and its current handle. `clear_digest` changes a local preference only after the host checks scope and completion. Never accept a timestamp from the page. Keep search, message text and drafts out of saved place. Unknown operations fail. Refresh, move, select, find and Back convey no write authority.

### Reply fields

Use the existing [communication records](../../server/crates/checklist-wire/src/protocol/dto/communication.rs) and [project records](../../server/crates/checklist-wire/src/protocol/dto/projects.rs) by exact type. Register only the relevant fields per read. Validate in the shared Wasm decoder before rendering. The proposed additions follow.

| Record | Names and limits |
| --- | --- |
| Work view | Computer adds `name_source,sessions`. Agent adds `activity,last_contact,stated_role,work` alongside verified `role`. Work uses `kind,project_id,id,key,title,state,role,since`. Page session overflow with the scoped session read. Bound the work preview and link to the full assignee list when clipped. |
| Received | Preserve `id` for each delivery, `session_id,message_id,task_id` and all existing receipt and purpose fields. Check authorized ticket status before offering a reply. |
| Activity | Page fields above plus rows with `id,project_id,kind,created_at,data.reason` and optional authorized `task_id`. Limit kind to 128 characters and reason to 256. |
| Groups | Project `id,project_id,ticket_count`. Ticket `project_id,id,key,title,revision,status_id,category,status_name,readiness,completed_at` and optional `attempt` with `phase,handler,provider,state,last_checkpoint,waiting_for_resource`. Verdict `project_id,id,task_id,key,title,verdict,created_at`. |
| Summary | `tickets_page` with `matched_count,tasks,overview_request_count,overview_requests,previous_cursor,next_cursor,has_more`. Use typed ticket rows. Request `project_id,id,kind,title,state,project_name,task_key`. Mark unavailable parts via `tickets_available,requests_available`. |
| Info | Extended Project adds optional `key_prefix,symbol,origin,workspace_label,required_gates,overrides,cleanup`. Bound the last three to lists of display strings. Suppress private facts for browser readers. |

### Boundary, paging and live changes

1. Share one manifest-pinned build of JS, CSS and `checklist-web-core`. Advertise reads and destinations by capability. Ignore the user agent. Validate view, protocol version, generation, request number, operation, fields and selected project before dispatch. Accept only one reply per request. A host maps displayed opaque handles to current authorized reads and destinations. Never accept a command, URL, local path, header, credential or arbitrary script. Keep service cursors inside the desktop host.
2. On web use the same-origin gateway with the exact route, method and query allowlists at edge, gateway, service and Wasm. New routes need their own read kinds, private route coverage and negative tests. Bind the new summary to `projects_read` plus explicit per-slice grants. The three new paths do not widen `surface=requests` or ticket filters. Use the current primary snapshot, grant generations, store incarnation and reader session. Batch per page. Do not fetch each ticket or each project in a loop. A new projection that cannot be expressed within existing visibility stays unavailable until separately reviewed.
3. Both channels' envelopes use `data` and `schema_version=1` for new projections. Retain existing typed envelopes on reused routes. Adapters validate scope, version, discriminant, required fields, canonical IDs, duplicates, row count, total and cursor consistency. Keep schema discriminants typed. Use lossless decimal strings for revisions and counts in JS. Render user content only as text. Cap at 2,048 active browser projects, 1–50 rows per page, 4,000 UTF-8 search bytes without NUL, 16 KiB targets, 4,096-byte opaque cursors, 4 MiB JSON, 256 KiB roster or Received pages and 4 MiB for a selected plain-text message. Reject unknown, duplicate or cross-surface parameters. A page that cannot fit a unit returns `RESULT_TOO_LARGE`. Keep the 15-second end-to-end read deadline.
4. Keep workspace snapshots, request previews and full messages `no-store` without validator reuse. Existing cacheable reads retain the bounded in-memory cache and exact strong validators after live authority checks. No shared disk cache. Bind cursors to channel, scope, normalized query, surface, limit, sort, grant generation and snapshot. On byte-limited Activity pages resume after the last emitted row. On `CURSOR_RESET` drop affected pages and validators and reload once from the start. Other failures keep their actual meaning.
5. Use one existing reconciled event stream per connection. Changes to projects, tickets, attempts, checkpoints, waits, reviews, requests, sessions, messages, delivery, history, taxonomy and policy invalidate their visible dependents. Refresh affected groups and badges together. A timed health boundary needs a scoped revalidation even without a new event. Coalesce changes, invalidate hidden pages and advance the applied frontier only after current reads succeed. On a gap rebootstrap before resuming. Restore selection by identity after reconnect. Ignore late results.
6. On archive, drop active-only rows and recompute totals. Allow explicit archived reads only where the route and audience support them. On web require the separately reviewed [CL-864 archived selector](shared-tickets-design.md#archived-projects). Exclude archived projects from active aggregates, streams and writes. On grant loss cancel reads, close affected details and sheets, purge stale rows, handles, counters and previews, then reconcile the remaining scope. Optional `CAPABILITY_FORBIDDEN` clears the affected read. Session loss or core 401/403 clears all protected data and subscriptions. A temporary failure shows stale state and bounded retry. Never switch to broader authority to recover.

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

Start **Shared Agents and Activity** and **Shared Overview and Project Info** together on synthetic responses. Start the foundation first for each shared dependency. The page modules can proceed as soon as CL-863 B releases them. Keep Settings as a native destination and Storage and Media as verification work. No administration port.

### Where the code fits

The [limits](../agents/code-quality-limits.md) and the checker's [Rust](../../server/crates/checklist-quality/src/manifests/paths.rs) and [Swift](../../server/crates/checklist-quality/src/manifests/swift_targets.rs) target rules apply independently to each landing. This tree has no `quality/limits.toml`. Allow 5,000 physical lines per production crate or Swift target and separately per test target, 500 per Rust source file, 400 per Swift source file, 700 per test file and 270 code lines per web module. The review measured these baselines before the sibling moves. Take fresh counts after those moves. Reserve **none** of their projected spare space.

| Existing unit | Lines now | Free | CL-865 net plan |
| --- | ---: | ---: | --- |
| ChecklistApp | 4,999 | 1 | Move 156 out before registration. At most 80 lines back for imports and composition, at most 4,923 on this base |
| ChecklistOverview | 3,257 | 1,743 | 0. Includes Activity and nested Agents |
| ChecklistOwner / ChecklistTransport | 5,000 each | 0 | 0 each |
| ChecklistMedia | 4,997 | 3 | 0 |
| ChecklistSharedWeb | 4,179 | 821 | 0. CL-863 C/D already project about 4,821 |
| ChecklistStorageSettingsTests / ChecklistOwnerActionsTests | 4,984 / 5,000 | 16 / 0 | 0 each |
| ChecklistSharedWebTests | 3,409 | 1,591 | 0. The two desktop slices alone need 1,600 |
| checklist-store-project-access | 4,975 | 25 | Move roster and Received out before dispatch changes. Net decrease required |

The following figures are planning ceilings **including** foundation code, moves, fixtures and registrations in that unit. New units start at zero. Use separate test directories and targets. Split tests across files within their limits.

| New unit | Production | Tests | Owner after foundation |
| --- | ---: | ---: | --- |
| `checklist-wire-reads` | 3,700 | 900 | F, existing portable protocol and route validation |
| `checklist-store-workspace-queries` | 1,500 | 500 | F, shared query rules |
| `checklist-store-workspace-people` / `checklist-wire-people` | 2,100 / 900 | 1,200 / 500 | 1A |
| `checklist-store-workspace-overview` / `checklist-wire-overview` | 2,300 / 900 | 1,200 / 500 | 2A |
| `ChecklistWorkspacePages` / `ChecklistWorkspacePagesTests` | 750 | 600 | F, registration and switching |
| `ChecklistWorkspacePeople` / `ChecklistWorkspacePeopleTests` | 1,300 | 900 | 1C |
| `ChecklistWorkspaceSummary` / `ChecklistWorkspaceSummaryTests` | 1,000 | 700 | 2C |
| `ChecklistWorkspaceSettings` / `ChecklistWorkspaceSettingsTests` | 550 | 500 | 3, includes native moves |
| `ChecklistWorkspaceAdminTests` | 0 | 600 | 4, tests only |

### F · Prepare the reads, modules and switches

One integrator prepares three independently buildable commits. Follow [CL-863 ownership](shared-needs-you.md#who-changes-which-file) and [CL-864 order](shared-tickets-design.md#order-in-practice). “After” means the **last overlapping commit**, including moves and any rework. Confirm release of the entire crate, Swift target or JS module before transfer. If a sibling splits or renames a ticket, follow the actual writer of the same unit. Reopen a shared file only in another exclusive slot. Never have two writers rely on edits to different sections of one file.

| Commit | Starts after | Exclusive work |
| --- | --- | --- |
| F server | CL-744, CL-863 A, CL-864 T0 contract, T1 store and T3 web-core | Rust manifests, crate map, predicates, routes, example responses, decoders, catalog and edge handoff below |
| F web | CL-863 B, CL-864 T0 page and T2 main pane | Web registry, imports, styles and edge tests below. Use the stable exports of 1B and 2B as they land |
| F Mac | CL-863 C and D, CL-864 T0 Mac and all remaining ChecklistApp writers including T7 | Package, target moves, surface registration, separate page switches, native callbacks and affected tests below |

Paths use `R = server/crates/`, `W = apps/web/` and `M = apps/macos/`. F creates each new crate, Swift target **and test target before assigning its directory**. Each handoff includes a compiling public interface used by production and passing checks. Exercise real existing reads and reject unsupported extensions explicitly until enabled. No unused exports, empty targets or unchecked stubs.

**F server.** Own `server/Cargo.toml`, `Cargo.lock`, affected checks, `server/sql/`, [the crate map](architecture.md#workspace-and-crate-boundaries) and `api.md`. Amend the map and manifests in the same commit as each move. The arrows below are dependencies. No reverse edges.

- Extract `checklist-wire`'s `protocol/`, `browser_selector` and `json_input` into `checklist-wire-reads` and re-export them from `checklist-wire`. Register `ReadKind,ReadPath,ReadQuery` there. Each new `checklist-wire-{people,overview}` depends on reads only among workspace crates. It owns its DTOs and portable decoder used by both channels. `checklist-web-core` delegates through its `lib.rs` and `rich.rs` exports. Reuse an equivalent preceding extraction if already done.
- Move shared predicates from `checklist-store-owner-service/src/owner_inbox/` and `checklist-store-project-service/src/projects/ticket_page/` to `checklist-store-workspace-queries` **before 2A**. Both original services and both new store crates call it. It may depend on `checklist-domain` and `checklist-store-core` only. Keep selection audience explicit. Compare native results before and after the move.
- `checklist-store-project-access` delegates to both new store crates, each using its own wire crate, queries, domain and store core. Pass a scoped transaction, validated window and permitted IDs through a narrow interface. Move `src/browser/rich/agents.rs` to people and the project display read to overview. Keep shared dispatch, fences, validators and cursor handling in project access. No dependency from project access to owner service.
- Own `checklist-api-identity/src/browser/{routes,reads,owner_web}.rs`, `checklist-api-registry/src/registry/routes.rs`, the grant and event registrations in identity access and activity service, and `checklist-difftest/tests/workspace_routes.rs`. Wire both path families once, scope each slice inside the primary snapshot and test valid and denied combinations. The gateway consumes the shared matcher. Coordinate the matching Fleet `stacks/checklist/web-active.caddy.tmpl` change separately after T1. No external edit or deploy here.

Require zero net growth in the old Rust crates unless the checker demonstrates spare capacity. For every registry measure room at handoff, including imports, generated matches and test code. If a limit would break, split that responsibility in F and update the map **before** releasing the worker. Freeze dependencies at handoff. F's integrator alone refreshes the SQL catalog in reserved turns for 1A and 2A. Gate each landing with its catalog, affected plan tests and quality checks.

**F web.** Own `W/workspace-pages.js`, `app.js`, `main.js`, `main-pane.js`, `list-page.js`, `project-view.js`, `routes.js`, `navigation.js`, `layout.js`, `style.css`, `events.js`, `host.js` and `testing/edge.js`. Register the routes and page exports as each pair becomes available. Keep existing exports callable until the switch. No other CL-865 worker edits these modules. Update `web-client.md` and `ui.md` in one documentation slot after the last CL-863/864 writer.

**F Mac.** Own `M/Package.swift`, `scripts/affected_checks.py`, `Sources/ChecklistApp/App/` and the initial moves. Move the three files in `ChecklistApp/ProjectInfo/` and the row-list `facts` overload in `Tickets/WatchDetailView.swift` to WorkspaceSettings. Preserve native access and existing test imports through package entries and the app's module exports. This target uses WatchCore, Style, Evidence, ProjectSettings, Owner and Transport. Keep the real rule change and confirmation here.

The app composes WorkspacePages and WorkspaceSettings. WorkspacePages registers People and Summary with the existing package surface interface. Both surfaces depend on SharedWeb and accept typed navigation callbacks. They import neither WebKit nor a signing module. Settings imports neither web target. CL-863 C or T0 must expose surface-supplied path validation, fields and cursor names before handoff. Fail the import and size checks before transferring any directory if a boundary breaks.

### Children and handoffs

Each row owns all files including tests in its named new crates or targets after F hands them over. Swift source lives under `M/Sources/<target>/` and tests under `M/Tests/<target>Tests/`. Web prefixes include flat JS, CSS and test files. No child edits another's target.

| Child | CL-863 / CL-864 predecessors and local gate | Exclusive scope and exit proof |
| --- | --- | --- |
| **1A · Shared Agents and Activity reads** | A / T0 contract, T1, T3 via F server | People store and wire crates. Work roster, sessions, Received and Activity only. Prove visibility, quiet vs ended, receipt identity, search, cutoff and paging. |
| **1B · Shared Agents and Activity pages** | B / none | `W/agents-view.js`, `workspace-agents*`, `workspace-activity*`. Grouping, full message, timeline, retry, links, focus and live updates. Keep the composer separate. |
| **1C · Desktop Agents and Activity** | C, D / T0 Mac and App writers through T7 via F Mac | WorkspacePeople and its tests. Verify both surfaces, selection, composer and computer destinations and refused forged opens. |
| **2A · Shared Overview counts, search and Info** | A / T0 contract, T1, T3 via F server | Overview store and wire crates. Groups, summary and opt-in Info only. Compare native counts, order, grants, preview, previous and next on real reads. |
| **2B · Shared Overview and Project Info pages** | B / none | `W/info-page.js`, `workspace-overview*`, `workspace-info*`. Reuse infoView. Prove rows 67–71, clipping, deduplication, search, digest and independent failures. |
| **2C · Desktop Overview and Project Info** | C, D / T0 Mac and App writers through T7 via F Mac | WorkspaceSummary and its tests. Verify both surfaces, multiwindow baseline, request and ticket handoff and no policy change. |
| **3 · Preserve the trusted Project Settings handoff** | Same as 2C via F Mac | WorkspaceSettings and its tests. Prove exact project, rule control, cancellation, stale revisions and rows 162–189. Exercise the entry with 2C. |
| **4 · Verify native Storage and Media administration** | Same as 1C via F Mac and the last CL-863 warning handoff | WorkspaceAdminTests only. Reuse native coverage and verify changed destinations for rows 190–201 and every listed Media group. |
| **J · Qualify each page** | All three F handoffs and that page's reviewed slices | Combined checks and evidence only. The orchestrator alone pins `M/Bundle/WebApp.sha256` after sibling pins and handles quality inventory. No registration waits for J. |

CL-863 retains the inbox, count, warning, forms and approvals. CL-864 retains ticket, Epic and Triage views, filters, history, notes and mutations. Route to current destinations until the relevant switch passes. Keep 1B and 2B independently testable on fixtures. Qualify 1B/1C with 1A and 2B/2C with 2A. Serialize the warm Mac build lane and any shared manifest, edge or catalog edits. Report actual additions, tests and retained code separately. CL-862's installed evaluation governs rollout. No permission to switch defaults follows from a passing design.

## What qualifies a page

1. A separate reviewer exercises every relevant [function-map row](shared-mac-web-functions.md), including the later Agents additions. Record row, fixture, native result, shared result, screen or receipt, regression and verdict. Preserve a one-press Shared or Native choice per page and per window. Verify rollback after a crash, an unreadable bundle and an offline launch. Retiring any fallback is a separate decision under the existing stop rules.
2. Compare the same scripted service, permissions and time on native and shared. Cover zero and 21 projects, repeated IDs across projects, 2,048 live projects, 51 rows, 1,500 tickets, hidden and revoked projects and one explicitly archived scope. Test an empty project, blocked or quiet work, accepted-child progress, an overdue wait, a non-active claimed ticket, three versus four reviews per project, snoozed requests, a locally clipped four-row digest, an exact cutoff tie and a multi-page digest. Assert exact rows, targets, totals and order on every page. Repeat a ticket across groups. Check the 17-row cap, one working row per ticket, Show all without a cursor and no premature baseline advance. Include a case where requests, actionable items, open tickets and visible rows all differ.
3. Compare gateway and prefixed replies from one snapshot for each read, with equal rights and then a narrower browser scope. Expect the same typed payload at equal visibility apart from opaque cursors. Prove a private event cannot affect counts or search. Exercise a session with no computer, quiet, ended and revoked sessions, an unacknowledged relay, repeated deliveries, a closed and reopened ticket and a ticket-free note. Hold an old response through a project change, inject 100 changes, disconnect, reset cursors, reconnect, switch views and revoke a grant in flight. Check focus, scroll, pending drafts and zero data outside the new scope. Test malformed, duplicate, crossed and oversized parameters, forged handles, frames and every unadvertised verb.
4. For **each signed action reached**, compare canonical native arguments, change the observed revision or evidence before confirmation and demand refusal. Lose the reply, press again, restart and verify one effect, one reconciled receipt and the same draft. Run against disposable fixtures. Preserve the native Media security suite and signed action timings.
5. Use [the measurement contract](shared-mac-web.md#measurement-contract) on the same hardware and data. Ten paired cold and warm trials must keep median and p95 first usable content, search and live reconciliation within native + 250 ms, p95 scroll interval within one refresh, CPU within +0.25 core and peak simultaneous RSS including helpers within +200 MiB. Record settled memory after closing and require no press-to-record regression. Exercise keyboard, VoiceOver, zoom, touch and narrow layouts on the real engines. Record WebView2 and Narrator separately when available. Never infer Windows qualification from Mac or Chromium.
6. Run affected web, Swift, Rust, route and [SQL plan checks](../agents/code-quality-limits.md#sql-plan-build-guard-cl-691) on warm trees. Report differences before passes. Do not enable a page with an unexplained missing function, count mismatch, authority leak or unresolved performance regression.
