# Shared pages and native services by function

Use this list with the [architecture and stop points](shared-mac-web.md). Check each row by exercising it before replacing its current view. Record both routes, fixtures, outcome and evidence per row. A missing function keeps the old route available. Removing one requires the owner’s own words, date and scope. No removal is approved here.

## Reading the list

The first 197 rows reproduce the function names from the 6 December 2026 10A app feature parity report. Each source gives the report line and its original Swift location under the frozen app’s ChecklistApp directory. The six sections have 32, 22, 42, 31, 40 and 30 rows. The original report classified 164 restored, 25 retained, six server ready and two pending server. Those are historical classifications. For example, the managed restore route does not confer permission to import arbitrary Finder backups.

**Web** describes the browser code at client commit `09febfbf`, by inspection, independent of deployment or live grants. “yes” means the listed workflow is present, “part” means only part of it, often just the read, “no” means missing and “native only” means platform-dependent. The 23 December audit was the starting point. Basic answers still lack partial submission. The project tab now pages waiting items by round and orders stills, without full round selection or saved filters. Inline comparisons now include still pictures. These are source findings, not installed qualification.

**Destination** gives the proposed shared page unless marked native. All Mac reads, journals, drafts, signature checks and file operations use the services in the architecture. Browser rights stay fixed. A sheet marked native for administration remains there until an explicit later move. Overview, Activity, Agents, project settings, storage and rare sheets each need the owner’s decision. The shared take player targets all three platforms. Keep native fallback and trusted inspection through qualification. Preserve the historical limitations in rows 88, 89, 147, 153 and 195. The canceled personal assistant and retired local database have no new route.

## Workspace, navigation and capture

| 10A line and original source | Function | Web | Destination and boundary |
| --- | --- | --- | --- |
| 15 · `Views/SidebarView.swift:19` | Project sidebar and selection | part | Workspace sidebar and project tabs |
| 16 · `Views/ProjectPicker.swift:25` | Project switcher popover with All Projects and New/Settings actions | part | Workspace sidebar and project tabs |
| 17 · `Views/ContentView.swift:130` | Sidebar show/hide, drag width and keyboard width adjustment | part | Workspace sidebar and project tabs |
| 18 · `Views/ProjectWorkspaceTabs.swift:3` | Ticket/Epic project tabs | yes | Workspace sidebar and project tabs |
| 19 · `App/ChecklistApp.swift:61` | Multiple workspace windows, independent state, New Window ⌥⌘N | native only | Native window registry, for independent windows and scoped restoration |
| 20 · `App/ChecklistApp.swift:101` | Reopen Last Workspace and restore its navigation state | native only | Native window registry, for independent windows and scoped restoration |
| 21 · `App/ChecklistApp.swift:90` | Settings menu ⌘, and gear shortcut | native only | Native Settings and View menus, for system shortcuts and global preferences |
| 22 · `App/ChecklistApp.swift:110` | View menu text size bigger/smaller/actual, ⌘+/⌘−/⌘0 and size preference | native only | Native Settings and View menus, for system shortcuts and global preferences |
| 23 · `App/ChecklistApp.swift:117` | Navigate menu Next/Previous Ticket, ⌥⌘↑/↓ | no | Workspace navigation and Tickets toolbar, with native focus and menu dispatch |
| 24 · `App/ChecklistApp.swift:122` | Navigate Back ⌘[ and detail close/Escape | part | Workspace navigation and Tickets toolbar, with native focus and menu dispatch |
| 25 · `App/ChecklistApp.swift:125` | Navigate Overview ⌘1 and Needs You ⌘2 | no | Workspace navigation and Tickets toolbar, with native focus and menu dispatch |
| 26 · `App/ChecklistApp.swift:129` | Refresh ⌘R and Settings refresh | part | Workspace navigation and Tickets toolbar, with native focus and menu dispatch |
| 27 · `Views/ContentView.swift:65` | Find ⌘F and searchable ticket keys, title/brief and notes | part | Workspace navigation and Tickets toolbar, with native focus and menu dispatch |
| 28 · `Views/ContentView.swift:174` | Connecting, stale and retry states | yes | Workspace status banner and native Connection for trust recovery |
| 29 · `Views/ContentView.swift:79` | Global last-change recovery and durable queue/admission banner | no | Native command journal for crash recovery, shown in Workspace |
| 30 · `Views/CaptureViews.swift:145` | New Project sheet ⌘⇧N, name/prefix/accent and workspace picker | no | Project Settings · New project, native folder picker and enrolled host for workspace proof |
| 31 · `Views/CaptureViews.swift:31` | New Ticket sheet ⌘N with project, Epic, title and brief | no | Tickets · New ticket |
| 32 · `Views/CaptureViews.swift:45` | Capture kinds, project defaults and Bug/Playtest starter fields | no | Tickets · New ticket |
| 33 · `Views/CaptureEpicCreator.swift:1` | Create Epic inline during capture and select it | no | Tickets · New ticket |
| 34 · `Views/AttachmentCaptureSection.swift:23` | Capture attachments by Finder selection | no | Tickets · Capture queue, native Finder and transfer service for file grants and references |
| 35 · `Views/AttachmentCaptureSection.swift:24` | Capture paste/drop, managed copy or local reference, and remove queued files | no | Tickets · Capture queue, native Finder and transfer service for file grants and references |
| 36 · `Views/CaptureViews.swift:55` | Capture draft persistence, stale target reconciliation and retry without duplicating ticket | no | Native capture journal for durable, scoped retry |
| 37 · `Support/QuickCapturePanel.swift:112` | Floating Quick Capture with closed workspace windows | native only | Native Quick Capture, for access outside a page and OS input |
| 38 · `Support/QuickCapturePanel.swift:132` | Menu-bar Quick Capture and show/hide preference | native only | Native Quick Capture, for access outside a page and OS input |
| 39 · `Views/QuickCaptureView.swift:146` | Global ⌃⌥⌘N, record/change/disable and restore shortcut | native only | Native Quick Capture, for access outside a page and OS input |
| 40 · `App/ChecklistApp.swift:42` | Dock/Finder file drop opens Quick Capture with input | native only | Native Quick Capture, for access outside a page and OS input |
| 41 · `Views/QuickCaptureView.swift:25` | Quick Capture project/Epic paging and creation, Finder/clipboard/panel drop | native only | Native Quick Capture, for access outside a page and OS input |
| 42 · `Views/QuickCaptureView.swift:93` | Quick Capture close to saved draft, send ⌘Return and open-ticket receipt | native only | Native Quick Capture, for access outside a page and OS input |
| 43 · `Support/QuickCapture.swift:315` | Quit-time capture guard and retained unsent work | native only | Native app termination guard, for flushing durable drafts before exit |
| 44 · `Support/SettingsModalPresentation.swift:196` | Window-anchored modal Settings with dismissal and focus restoration | native only | Native Settings, for window modality and focus |
| 45 · `Views/ContentView.swift:65` | Toolbar clear search control | part | Tickets · Search |
| 46 · `Support/QuickCapturePanel.swift:139` | Menu-bar clipboard capture, open main app and quit | native only | Native Quick Capture, for access outside a page and OS input |

## Tickets, Overview and Activity

| 10A line and original source | Function | Web | Destination and boundary |
| --- | --- | --- | --- |
| 52 · `Views/TaskWorkspaceView.swift:80` | Global and per-project Tickets, status-grouped rows, paging and retry | yes | Tickets · Lists and view options |
| 53 · `Views/TaskWorkspaceView.swift:198` | Done, Archived and Canceled browsing | part | Tickets · Lists and view options |
| 54 · `Models/TicketVisibility.swift:4` | Trash browsing | no | Tickets · Lists and view options |
| 55 · `Views/TaskWorkspaceView.swift:276` | Status categories, Parked aggregate and custom statuses | part | Tickets · Lists and view options |
| 56 · `Views/TicketListFilterControls.swift:19` | Tag any/all/none and multiselect | part | Tickets · Lists and view options |
| 57 · `Views/TicketListFilterControls.swift:27` | Planned and current assignee, segmented choices with worker pagination | part | Tickets · Lists and view options |
| 58 · `Views/TicketListFilterControls.swift:31` | Epic and Triage filters | yes | Tickets · Lists and view options |
| 59 · `Views/TaskWorkspaceView.swift:268` | Manual/priority/recent sorting and status/Epic/flat grouping | yes | Tickets · Lists and view options |
| 60 · `Views/TicketListFilterControls.swift:38` | Personal views create/update/remove/reset and project-default view | no | Tickets · Lists and view options |
| 61 · `Views/TaskWorkspaceView.swift:120` | Click and key focus, Space evidence preview, interaction-stable refresh | part | Tickets · Row actions, native preview and clipboard for OS access |
| 62 · `Views/TaskWorkspaceView.swift:348` | Ticket context menu Open and Copy Key | no | Tickets · Row actions, native preview and clipboard for OS access |
| 63 · `Views/TaskWorkspaceView.swift:147` | Multi-select, select/clear sets and show eligible count | no | Tickets · Bulk edit and Undo |
| 64 · `Views/TicketBulkEdit.swift:131` | Bulk status/ready/cancel/reopen preview and apply | no | Tickets · Bulk edit and Undo |
| 65 · `Views/TicketBulkEdit.swift:138` | Bulk tag, assignee, Epic, Triage and archive operations | no | Tickets · Bulk edit and Undo |
| 66 · `Views/TicketBulkEdit.swift:177` | Bulk skip refused/apply eligible, receipt and compensating Undo | no | Tickets · Bulk edit and Undo |
| 67 · `Views/OverviewView.swift:13` | Overview destination, project cards/counts and cross-project drill-down | no | Overview · Project summaries and drill-down |
| 68 · `Views/OverviewView.swift:300` | Overview requested answers and review/pickup/active attention | no | Overview · Project summaries and drill-down |
| 69 · `Views/OverviewView.swift:105` | Overview working now, quiet/stale work, recovery and grouped drill-down | no | Overview · Project summaries and drill-down |
| 70 · `Views/OverviewView.swift:180` | Overview latest review outcome cards by project | no | Overview · Project summaries and drill-down |
| 71 · `Views/OverviewView.swift:231` | Overview completed-since digest, show all and clear baseline | no | Overview · Project summaries and drill-down |
| 72 · `Views/ActivityView.swift:9` | Project Activity timeline, match counts, paging and retry | no | Activity · Timeline |
| 73 · `Views/ActivityView.swift:13` | Activity event type, project, relative time and reason | no | Activity · Timeline |

## Details, Triages and Epics

| 10A line and original source | Function | Web | Destination and boundary |
| --- | --- | --- | --- |
| 79 · `Views/TaskDetailView.swift:49` | Bounded ticket detail, close/back, key, title, brief, status, dates and priority | yes | Ticket detail · Read and edit |
| 80 · `Views/RichTextView.swift:30` | Rich Markdown blocks, raw and styled values, code/technical disclosure | part | Ticket detail · Read and edit |
| 81 · `Views/TaskDetailView.swift:63` | Edit title, brief, outcome, acceptance, priority, tags and retain revision-bound draft | no | Ticket detail · Read and edit |
| 82 · `Views/TicketNextActionBar.swift:28` | Status/reason display and next-action eligibility | part | Ticket detail · Read and edit |
| 83 · `Views/TaskDetailView.swift:207` | Status picker and mark Ready, return to queue, change priority and tags | no | Ticket detail · Read and edit |
| 84 · `Views/TicketRetirementControls.swift:14` | Cancel/reopen with reason | no | Ticket detail · Read and edit |
| 85 · `Views/TaskAssignmentSheet.swift:38` | Planned assignee Me/Unassigned or eligible worker, reason and stale-draft handling | no | Ticket detail · Read and edit |
| 86 · `Views/ArchiveTicketSheet.swift:1` | Archive/unarchive with optional archive sheet | no | Ticket detail · Archive and storage preview |
| 87 · `Views/PlaytestBundleView.swift:86` | Cleanup impact preview during ticket archive | no | Ticket detail · Archive and storage preview |
| 88 · `Views/TicketRetirementControls.swift:9` | Trash move/restore and single-ticket Undo with current revision | no | Tickets · Trash browser and history. Mutation controls were already retired in 10A. Keep contract and record gap |
| 89 · `Models/TicketPurgePreview.swift:1` | Permanent purge and minimal tombstone preview (retained legacy contract) | no | Ticket detail · Retirement history. Keep purge preview contract dormant, no existing owner panel |
| 90 · `Views/RelatedTicketsView.swift:28` | View related tickets, canonical duplicate redirect and prerequisite gates | part | Ticket detail · Links and prerequisites |
| 91 · `Views/RelatedTicketsView.swift:89` | Add related/duplicate/prerequisite link, required or ordering-only and candidate search | no | Ticket detail · Links and prerequisites |
| 92 · `Views/TaskDetailView.swift:309` | Ticket note, scoped audience and exact mention resolution | part | Ticket detail · Notes, history and delivery, native file picker for attachments |
| 93 · `Views/TaskDetailView.swift:331` | Ticket note attachment and media-preserving rich composer | no | Ticket detail · Notes, history and delivery, native file picker for attachments |
| 94 · `Views/NoteCorrectionActions.swift:23` | Own note correction and retraction with retained original | no | Ticket detail · Notes, history and delivery, native file picker for attachments |
| 95 · `Views/TaskDetailView.swift:118` | Ticket events/history paging, separate notes and family history | yes | Ticket detail · Notes, history and delivery, native file picker for attachments |
| 96 · `Views/TriageMessagesView.swift:138` | Delivery details, queued/pickup/acknowledged evidence and recipient changes | part | Ticket detail · Notes, history and delivery, native file picker for attachments |
| 97 · `Views/TaskDetailView.swift:298` | Add or update ordinary attachments, managed copy and Open in… | part | Ticket detail · Files, native transfer and Open in for verified bytes and OS launch |
| 98 · `Previews/FilePreviewSheet.swift:18` | Preview file metadata and missing/cleaned evidence states | yes | Ticket detail · File inspector |
| 99 · `Previews/MarkdownPreview.swift:17` | Styled/raw Markdown and text attachments | no | Ticket detail · File inspector |
| 100 · `Previews/FilePreviewThumbnail.swift:12` | Native still image thumbnails and authorized Quick Look | part | Native Quick Look and thumbnails for verified leases, opened from Files |
| 101 · `Views/TaskDetailView.swift:479` | Ticket open owner requests, allowed actions and prior saved response link | no | Ticket detail · Requests, deep link to Needs You |
| 102 · `Views/InlineTriageRow.swift:1` | Inline Triage expansion, counts and per-status ticket group routing | yes | Tickets · Triage list and detail |
| 103 · `Views/TaskWorkspaceView.swift:177` | Past, archived and empty Triage browser | no | Tickets · Triage list and detail |
| 104 · `Views/TriageDetailView.swift:30` | Triage brief, current orchestrator, member intervals and actor history | part | Tickets · Triage list and detail |
| 105 · `Views/TriageDetailView.swift:160` | Frozen batch list/detail with phase and historical lineage | no | Triage detail · Frozen batches |
| 106 · `Views/TriageMessagesView.swift:69` | Triage notes, delivery states and send ⌘Return | no | Triage detail · Notes |
| 107 · `Views/CreateTriageSheet.swift:1` | Create Triage plan and edit its name/purpose | no | Triage detail · Plan and membership, native handoff for verified orchestrator |
| 108 · `Views/TriageDetailView.swift:78` | Archive/restore Triage and show affected members | no | Triage detail · Plan and membership, native handoff for verified orchestrator |
| 109 · `Views/TriageDetailView.swift:66` | Add/remove Triage members and apply status to all atomically | no | Triage detail · Plan and membership, native handoff for verified orchestrator |
| 110 · `Models/TriageOrchestration.swift:5` | Triage orchestration state and available transition | part | Triage detail · Plan and membership, native handoff for verified orchestrator |
| 111 · `Views/EpicWorkspaceView.swift:5` | Epic list/detail, full brief, archived switch and member rows | part | Epics · Catalog, detail and membership |
| 112 · `Views/EpicWorkspaceView.swift:22` | Epic progress count and full-scope catalog query | part | Epics · Catalog, detail and membership |
| 113 · `Views/EpicWorkspaceView.swift:54` | Create Epic sheet | no | Epics · Catalog, detail and membership |
| 114 · `Views/EpicDetailView.swift:26` | Edit Epic name/brief, preserve unsaved draft | no | Epics · Catalog, detail and membership |
| 115 · `Views/EpicDetailView.swift:45` | Epic contained-ticket visibility and link | yes | Epics · Catalog, detail and membership |
| 116 · `Views/EpicDetailView.swift:65` | Epic add/move/remove using scoped picker and confirmation | no | Epics · Catalog, detail and membership |
| 117 · `Views/ContentView.swift:46` | Click outside detail to dismiss, preserve interaction during pane changes | no | Workspace detail pane and focus restoration |
| 118 · `Views/TicketEpicSection.swift:35` | Ticket primary Epic picker, paging and confirmed move | no | Ticket detail · Primary Epic |
| 119 · `Views/ArchivedProjectNotice.swift:11` | Archived project owner notice and restore in Tickets | no | Tickets and Epics · Archived project banner |
| 120 · `Views/RichTextView.swift:55` | Copy/reveal exact rich source and inspect structured tables, charts and embedded files | no | Ticket detail · Rich evidence, native file access for protected originals |

## Requests, conversations, work and review

| 10A line and original source | Function | Web | Destination and boundary |
| --- | --- | --- | --- |
| 126 · `Views/NeedsYouView.swift:24` | Needs You actionable read with Requests/Snoozed and request drill-down | part | Needs You · Requests and Your Tickets |
| 127 · `Views/NeedsYouView.swift:28` | Your Tickets list and human-work attention count | no | Needs You · Requests and Your Tickets |
| 128 · `Support/DockBadge.swift:4` | Dock Needs You badge and independent preference | native only | Native Dock and Settings for OS badge and permission |
| 129 · `Views/RequestDetailView.swift:185` | Prompt instructions, fixed and custom answer selections, free text and partial response | part | Needs You · Request form and history, native drafts and receipts for recovery |
| 130 · `Views/RequestDetailView.swift:75` | Answer shortcut, draft retention and changed-form recovery | part | Needs You · Request form and history, native drafts and receipts for recovery |
| 131 · `Views/RequestDetailView.swift:158` | Clarify/cannot do, snooze/unsnooze and cancel with receipt | part | Needs You · Request form and history, native drafts and receipts for recovery |
| 132 · `Support/RequestAnswerDeliveryProjection.swift:3` | Saved responses, original choice labels and delivery detail | part | Needs You · Request form and history, native drafts and receipts for recovery |
| 133 · `Views/RequestDetailView.swift:207` | Request attachment Finder upload, removal and optional explanation | no | Needs You · Requested files, native picker and machine proof for local references |
| 134 · `Views/RequestDetailView.swift:209` | Request reference/managed-copy choice and relink external file | no | Needs You · Requested files, native picker and machine proof for local references |
| 135 · `Views/RequestDetailView.swift:173` | Copy command from exact request | no | Needs You · Request instructions and native pasteboard for explicit copy |
| 136 · `ImageReview/ImageReviewSheet.swift:18` | Image comparison sheet, current/previous candidates, Space Quick Look and inspected selection | part | Needs You · Evidence comparison, native verified inspector for Quick Look and frame review |
| 137 · `ImageReview/ImageFrameReviewPreview.swift:33` | Animated frame/sprite sheet, pause and scrub controls | part | Needs You · Evidence comparison, native verified inspector for Quick Look and frame review |
| 138 · `Views/ReviewDetailView.swift:278` | Owner verification and exact review response | no | Needs You · Owner verification, native signing for exact evidence |
| 139 · `Views/TaskSessionsView.swift:31` | Ticket work sessions table, current and prior attempts/checkpoints | yes | Ticket detail · Sessions and health |
| 140 · `Views/TaskSessionsView.swift:73` | Work health, warnings and exact stopped-handler recovery | no | Ticket detail · Sessions and health |
| 141 · `Views/HumanWorkActions.swift:19` | Human implementation claim/start, release and save checkpoint | no | Ticket detail · Owner work, native claim vault for held credentials |
| 142 · `Views/HumanWorkActions.swift:31` | Acknowledge workflow for active human work | no | Ticket detail · Owner work, native claim vault for held credentials |
| 143 · `Views/HumanWorkActions.swift:36` | Submit current evidence or recorded-decision evidence | no | Ticket detail · Owner work, native claim vault for held credentials |
| 144 · `Views/ProviderMessageReadinessView.swift:9` | Provider readiness, actual target and existing-conversation access | no | Ticket detail · Conversations, native Settings for provider proof |
| 145 · `Views/TaskHandoffSheet.swift:27` | Prepare native continuation, copy instruction and explicit app open | native only | Native handoff for pasteboard and external app launch |
| 146 · `Views/TaskSessionsView.swift:166` | Allow/revoke exact session connection access where supported | no | Native Connection for issuer and session authorization checks |
| 147 · `Views/ReviewRequirementsEditor.swift:5` | Review requirements editor and summary per ticket | no | Ticket detail · Requirements, opens Project Settings · Work. Preserve lack of ticket override until supported |
| 148 · `Views/ReviewDetailView.swift:61` | Review current or previous submission, target switch and open exact evidence | part | Ticket detail · Reviews and findings, native exact evidence and waiver signing |
| 149 · `Views/ReviewDetailView.swift:313` | Review outcomes, findings, rationale, report and reviewed submission | part | Ticket detail · Reviews and findings, native exact evidence and waiver signing |
| 150 · `Views/ReviewDetailView.swift:345` | Waive unresolved finding with exact reason | no | Ticket detail · Reviews and findings, native exact evidence and waiver signing |
| 151 · `Views/ReviewDetailView.swift:132` | Start or retry independent review, select reviewer and copy prepared instruction | no | Ticket detail · Review preparation, native handoff for provider launch |
| 152 · `Views/ReviewDetailView.swift:447` | Release prior owner review claim without verdict | no | Ticket detail · Reviews, native claim vault for exact release |
| 153 · `Support/ReviewAssessment.swift:3` | Record review outcome for an independent reviewer claim | no | Ticket detail · Verdict history, native owner verification via Needs You. Independent verdict stays with eligible reviewer |
| 154 · `Views/ReviewDetailView.swift:125` | Complete accepted ticket after current gates | no | Ticket detail · Completion and evidence |
| 155 · `Views/PlaytestBundleView.swift:17` | Work evidence measures, parsed test result evidence and playtest acceptance bundle | no | Ticket detail · Completion and evidence |
| 156 · `Views/ReviewDetailView.swift:174` | Reveal captured source in Finder or inspect source result | native only | Native Finder reveal for verified local locator, Ticket detail for source facts |

## Projects, settings and storage

| 10A line and original source | Function | Web | Destination and boundary |
| --- | --- | --- | --- |
| 162 · `Views/ProjectSettingsView.swift:43` | Project Settings sheet with Identity, Work and Storage controls | no | Project Settings · Identity and section navigation |
| 163 · `Views/ProjectSettingsView.swift:60` | Edit project name and future key prefix | no | Project Settings · Identity and section navigation |
| 164 · `Views/ProjectIcon.swift:5` | Built-in project symbol and accent display | part | Project Settings · Identity and section navigation |
| 165 · `Views/ProjectSettingsView.swift:61` | Choose built-in project symbol and accent | no | Project Settings · Identity and section navigation |
| 166 · `Views/ProjectSettingsView.swift:55` | Choose, normalize and upload icon image | no | Native image picker and transfer service for bounded normalization and upload |
| 167 · `Views/ProjectSettingsView.swift:56` | Clear imported icon and return to selected symbol | no | Project Settings · Identity and section navigation |
| 168 · `Views/ProjectIcon.swift:5` | Display managed artwork in sidebar, picker and settings | yes | Workspace and Project Settings · Identity, verified icon bytes from native transfer queue on Mac |
| 169 · `Views/ProjectSettingsView.swift:120` | Show workspace information and choose/rebind folder | no | Project Settings · Workspace, native enrolled host for authenticated binding |
| 170 · `Views/SidebarView.swift:75` | Archived project browser and ticket access | no | Workspace · Archived projects and Project Settings · Lifecycle |
| 171 · `Views/ArchivedProjectNotice.swift:18` | Archive/restore project with guarded confirmations | no | Workspace · Archived projects and Project Settings · Lifecycle |
| 172 · `Views/ProjectSettingsView.swift:65` | Edit project brief and pinned decisions, including per-kind applicability | part | Project Settings · Work and defaults, native notification delivery for OS alerts |
| 173 · `Views/ProjectSettingsView.swift:139` | Workflow presets, provider participation and coordinator/worker/reviewer routing | part | Project Settings · Work and defaults, native notification delivery for OS alerts |
| 174 · `Views/ProjectSettingsView.swift:152` | Review/owner approval gates, human-decision evidence, per-kind overrides and batch completion mode | no | Project Settings · Work and defaults, native notification delivery for OS alerts |
| 175 · `Views/ProjectSettingsView.swift:171` | Policy preview and future-attempt vs active-checkpoint application | no | Project Settings · Work and defaults, native notification delivery for OS alerts |
| 176 · `Views/ProjectSettingsView.swift:151` | Owner-only agent-rule changes switch with current revision | no | Project Settings · Work, native trusted switch for owner authority |
| 177 · `Views/ReviewRequirementsEditor.swift:5` | Project/type review requirements, acceptance rules and template editor | no | Project Settings · Work and defaults, native notification delivery for OS alerts |
| 178 · `Views/ProjectSettingsView.swift:185` | Project capture kind defaults and starter hints | no | Project Settings · Work and defaults, native notification delivery for OS alerts |
| 179 · `Views/ProjectSettingsView.swift:194` | Project ticket layout and desktop alert defaults | no | Project Settings · Work and defaults, native notification delivery for OS alerts |
| 180 · `Views/ProjectSettingsView.swift:94` | Active work health policy and inactivity threshold | no | Project Settings · Work and defaults, native notification delivery for OS alerts |
| 181 · `Views/ProjectSettingsView.swift:103` | Create custom status with category and color | no | Project Settings · Statuses and tags |
| 182 · `Views/ProjectSettingsView.swift:104` | Rename/recolor/reorder status | no | Project Settings · Statuses and tags |
| 183 · `Views/ProjectSettingsView.swift:372` | Retire status, show affected tickets and choose replacement | no | Project Settings · Statuses and tags |
| 184 · `Views/ProjectSettingsView.swift:115` | Add, rename, recolor, reorder and retire tag | no | Project Settings · Statuses and tags |
| 185 · `Views/AppSettingsView.swift:25` | General version/status and agent-session help | native only | Native General Settings for bundle facts and session help |
| 186 · `Views/DesktopAlertPreferencesView.swift:3` | Global/per-project desktop alerts, macOS permission, open exact target and dismiss prior alert | native only | Native notifications for system permission and target routing |
| 187 · `Views/DiagnosticsExportSection.swift:6` | Save redacted diagnostics to selected location | native only | Native diagnostics export for redaction and destination access |
| 188 · `Views/ChecklistOrchestratorSettingsSection.swift:3` | Installation orchestrator designation, status/reload and revoke | no | Native Connection for installation-wide authority and revocation |
| 189 · `Views/AppSettingsView.swift:78` | Show Mac app data in Finder | native only | Native General Settings for Finder access to remote-client data only |
| 190 · `Views/AppSettingsView.swift:85` | Storage health, last verified backup/rehearsal, automatic status and retained bytes | no | Storage · Health, catalog and backup jobs |
| 191 · `Views/NeedsYouView.swift:96` | Backup failure card, affected ticket/request/note links and dismiss | no | Storage and Needs You · Backup attention |
| 192 · `Views/AppSettingsView.swift:91` | Record confirmed missing storage catalog and retain receipt | no | Storage · Health, catalog and backup jobs |
| 193 · `Views/AppSettingsView.swift:118` | Create verified backup with progress and final receipt | no | Storage · Health, catalog and backup jobs |
| 194 · `Views/AppSettingsView.swift:118` | Export portable backup or project data | no | Native export for verified bytes and owner-selected folder |
| 195 · `Views/AppSettingsView.swift:124` | Backup restore preview, manifest confirmation and prepare restored copy | no | Storage · Verified restore preview, native isolated importer required before any Finder restore |
| 196 · `Views/BackupRetentionSettingsView.swift:13` | Backup retention rule editor, reload and confirm change | no | Storage · Retention, prune and protected copies |
| 197 · `Views/BackupRetentionSettingsView.swift:36` | List retained backups, pin and preview/apply prune | no | Storage · Retention, prune and protected copies |
| 198 · `Views/BackupRetentionSettingsView.swift:36` | Inspect incomplete/unrecorded backups and retire historical protected copy | no | Storage · Retention, prune and protected copies |
| 199 · `Views/ArchiveCleanupSection.swift:10` | Project archive storage preset, threshold, budget and reload | no | Project Settings · Storage, with job receipts also on Ticket detail |
| 200 · `Views/TicketCleanupSettingsSection.swift:14` | Scheduled closed-ticket evidence delete and unchanged ticket purge settings | no | Project Settings · Storage, with job receipts also on Ticket detail |
| 201 · `Views/ArchiveCleanupSection.swift:46` | Cleanup state, refresh, result receipts, cancel/retry and Undo archive | no | Project Settings · Storage, with job receipts also on Ticket detail |

## Media review

| 10A line and original source | Function | Web | Destination and boundary |
| --- | --- | --- | --- |
| 207 · `Media/MediaReviewWorkspace.swift:8` | Project Media workspace, type navigation and retained history | part | Media review · Project tab, Project Settings for retained history |
| 208 · `Media/MediaReviewWorkspace.swift:29` | Create custom review type and adopt reviewed revision | no | Native Media type sheet for revision-bound setup and retirement |
| 209 · `Media/MediaReviewWorkspace.swift:55` | Enable native starter type | no | Native Media type sheet for revision-bound setup and retirement |
| 210 · `Media/MediaReviewWorkspace.swift:47` | Rename, retire and browse retired type rounds | no | Native Media type sheet for revision-bound setup and retirement |
| 211 · `Media/MediaReviewWorkspace.swift:97` | Choose round by state, paging and refresh | part | Media review · Rounds and list options |
| 212 · `Media/MediaReviewWorkspace.swift:113` | Create Draft round | no | Native Draft sheet for scoped creation and linking |
| 213 · `Media/MediaReviewWorkspace.swift:189` | Add Draft item and link item or round to scoped searchable ticket | no | Native Draft sheet for scoped creation and linking |
| 214 · `Media/MediaReviewWorkspace.swift:198` | Intake Finder file selection, per-file filename-to-metadata mapping | no | Native intake sheet for Finder, resumable transfers and confirmation |
| 215 · `Media/MediaReviewWorkspace.swift:160` | Pasted lines and TSV intake preview | no | Native intake sheet for Finder, resumable transfers and confirmation |
| 216 · `Media/MediaReviewWorkspace.swift:447` | Resume intake, assign slot/group, skip, freeze/confirm and capture remaining rows | no | Native intake sheet for Finder, resumable transfers and confirmation |
| 217 · `Media/MediaReviewWorkspace.swift:179` | Preview ready set with manifest and publish Draft round | no | Native publication sheet for exact manifest confirmation |
| 218 · `Media/MediaReviewWorkspace.swift:235` | Disposition filters, item list paging, custom columns, sort and two-level grouping | part | Media review · Rounds and list options |
| 219 · `Media/MediaOwnerComparison.swift:17` | Exact item comparison with current target, reference, candidate selection and notes | part | Media review · Comparison and Closer look, native take renderer and verified file service on Mac |
| 220 · `Media/MediaOwnerComparison.swift:280` | Inline still image comparison and exact image load | yes | Media review · Comparison and Closer look, native take renderer and verified file service on Mac |
| 221 · `Media/MediaPlaybackComparison.swift:395` | Bounded video/audio comparison, play/pause/unload and original open | part | Media review · Comparison and Closer look, native take renderer and verified file service on Mac |
| 222 · `Media/MediaDirectionGrid.swift:255` | Direction grid with per-item action, group reload and synchronized play/pause | no | Media review · Cards and directions, native grid for synchronized group playback |
| 223 · `Media/MediaSimpleReview.swift:937` | Card quick review with suggestions, play all and Keep/flag shortcuts | part | Media review · Cards, native playback and decision controls pending owner decision |
| 224 · `Media/MediaOwnerComparison.swift:46` | Show/hide paged past approved examples and inspect their originals | no | Media review · Approved examples, native verified lease for winning original |
| 225 · `Media/MediaOwnerComparison.swift:73` | Approve exact project context or round-specific requires-action direction | no | Native context sheet for signed approval, migration and reinspection |
| 226 · `Media/MediaOwnerComparison.swift:77` | Reconcile changed context, keep pinned/migrate with reason and reinspect target | no | Native context sheet for signed approval, migration and reinspection |
| 227 · `Media/MediaOwnerComparison.swift:92` | Accept, Needs look, Changes requested, exclude and winner/basis inspection | no | Media review · Item actions, native desk for validated decisions and withdrawal |
| 228 · `Media/MediaOwnerComparison.swift:28` | Adopt/dismiss suggestions and clear flag/withdraw own decision | part | Media review · Item actions, native desk for validated decisions and withdrawal |
| 229 · `Media/MediaBulkActions.swift:330` | Bulk filter and select explicit items/group/all matching, preview exact selection | no | Native group decision sheet for exact selection, journal and retry |
| 230 · `Media/MediaBulkActions.swift:355` | Apply group decisions, resume unsent, retry only failures and show receipts | no | Native group decision sheet for exact selection, journal and retry |
| 231 · `Media/MediaRoundActions.swift:74` | Close round after readiness gates | no | Native round administration for destructive confirmations, readiness and receipts |
| 232 · `Media/MediaReviewWorkspace.swift:221` | Cancel reason, archive and retained originals/round history | no | Native round administration for destructive confirmations, readiness and receipts |
| 233 · `Media/MediaRoundActions.swift:1` | Delete eligible round and read deletion receipt | no | Native round administration for destructive confirmations, readiness and receipts |
| 234 · `Media/MediaRoundActions.swift:82` | Create successor round with selected items/dispositions | no | Native follow-up sheets for manifest, Epic and delivery checks |
| 235 · `Media/MediaRoundActions.swift:51` | Preview rework and create/reuse tickets in selected Epic | no | Native follow-up sheets for manifest, Epic and delivery checks |
| 236 · `Media/MediaReviewWorkspace.swift:295` | Send round result to linked ticket and show receipt | no | Native follow-up sheets for manifest, Epic and delivery checks |

## Changes since the parity audit

The source column names a client commit, sometimes with its later correction. Audit basis is the 88 entries from 6 December through the client tip, including the two 10A deliveries. A row records an observable function or a behavior that a replacement must keep. Restorations already listed above keep their 10A row. Merges, tests, file moves and build-only changes add no owner action. “Web” here refers to the function as worded, including read-only variants.

### Agents, host access and setup

| Source | Function | Web | Destination and boundary |
| --- | --- | --- | --- |
| 6d137c26 | Create or recover the owner pairing, see the origin, fingerprint and trust state | native only | Native Connection for identity and key continuity |
| 6d137c26 | Pair the Mac machine host with its verified workspace and desktop channel | native only | Native Mac pairing channel for local peer proof |
| 6d137c26 | Approve a CLI machine against the exact proposed issuer and grants | native only | Native approval command for device signing |
| 799affb6 | Approve a container machine with one provider and up to 32 distinct container bindings | native only | Native container approval command for workspace and provider checks |
| 40d85b10 | Admit source-free Mac provider scopes only within the approved workspace set | native only | Native approval policy for machine scope checks |
| 5b9f56c7 | Include Gemini in container approval and show its provider identity | part | Native enrollment for grants, Agents for display |
| 5b9f56c7 | Choose Gemini in routing, assignment and Triage or independent review preparation | part | Project Settings · Work and Ticket detail · Preparation |
| dcd1c9d6 / 4e6b65d9 | Validate a full or explicit supported capability set and refuse unsupported dispatch | native only | Native grant validator for current catalog and proof |
| 6d137c26 | Associate a host with an issuer | native only | Native machine administration for issuer verification |
| 6d137c26 | Rename a computer by verified identity | native only | Native machine administration for trusted labels |
| 6d137c26 | Replace machine grants | native only | Native machine administration for exact permission changes |
| 6d137c26 | Grant full access from a verified computer detail | no | Agents opens native grant confirmation for exact computer |
| 6d137c26 | Revoke the computer and verify the receipt | no | Agents opens native revocation for exact issuer |
| 6d137c26 | Filter by project or all projects, expand computers and page their sessions | part | Agents · Roster |
| 6d137c26 | Include quiet agents and refresh after activation | no | Agents · Roster |
| 6d137c26 | Distinguish claimed computer names and reported locations from verified observations and unknown hosts | part | Agents · Session detail |
| 6d137c26 | Explain native delivery proof, fallback pickup, readiness and diagnostics | part | Agents · Session detail |
| 6d137c26 | Open the selected agent’s current ticket, Triage or filtered work list | part | Agents · Current work |
| 6d137c26 | Group Received by project and ticket, including ticket-free notes and closed history | part | Agents · Received |
| 6d137c26 / b207e928 | Page deliveries, distinguish acknowledgment from transport and read full text | yes | Agents · Received |
| 6d137c26 / de3c097f | Compose a scoped note to the selected session with optional open ticket | part | Agents · Send note, native durable draft on Mac |
| 6d137c26 | Guard a changed recipient or closed ticket, reconcile its lost receipt | part | Agents · Send note, native journal for exact recovery |
| 433a2d86 | Copy exact project creation or folder binding instructions for the enrolled worker | no | Project Settings · Workspace, native clipboard for handoff |
| 433a2d86 | Prepare Codex or manual continuation with live claim and review instructions | native only | Native handoff for verified provider and explicit Send |
| 433a2d86 | Prepare current Triage and independent review prompts for an eligible conversation | no | Triage and Ticket detail · Preparation, native clipboard for dispatch |
| 6d137c26 | Reissue a recoverable upload against its original bytes and operation | native only | Native transfer service for file custody |

### Workspace, ticket lists and session behavior

| Source | Function | Web | Destination and boundary |
| --- | --- | --- | --- |
| 753fae2a | Bootstrap snapshot and cursor together, reconnect after a gap and refresh only affected views | yes | Workspace · Live updates, native SSE on Mac |
| 753fae2a | Keep pending input and selection during a refresh across windows | part | Workspace · Per-window navigation, native draft store for recovery |
| 05bc802b | Clear old Epic results when search or archive scope changes | part | Epics · Catalog |
| b5b3fcb8 / afdaf29a | Merge and order status sections within each Triage, keep member categories and counts | yes | Tickets · Grouped list |
| afdaf29a | Fetch the next ticket page while scrolling and restore navigation state | yes | Tickets · Paging and Workspace · Navigation |
| f685e900 | Bind bulk Triage apply to the preview’s membership snapshot | no | Tickets · Bulk edit |
| b594e8c0 | Show a changed selection after recovery of an earlier bulk apply | no | Tickets · Bulk receipts |
| 27708347 | Read up to 2,048 authorized projects with byte-bounded pages | yes | Workspace · Project picker and bootstrap |
| befbdf9b | Retry temporary bootstrap outages without signing out | yes | Workspace · Startup |
| f3f997e3 / 8b458421 | Bound projection memory, revalidate unchanged reads with scoped validators | yes | Workspace · Read cache, native transport owns Mac validators |
| 67ead272 | Browse a large board with bounded work and incremental row updates | yes | Tickets · Lists |
| 3994d49c / 25458aa0 | Invalidate facets across metadata changes, reset and navigation, reject stale in-flight responses | yes | Tickets · Filters |
| 25458aa0 | Serialize detail reload after reset | yes | Ticket detail · Refresh |
| 4099202f | Display note purpose, provenance and requested action | yes | Ticket detail · Notes and Agents · Received |
| 4099202f | Distinguish reply state from delivery or acknowledgment | yes | Ticket detail · Delivery and Agents · Received |
| 92519d22 | Show an active attempt’s resource wait without changing status or counts | yes | Tickets · Row |
| 92519d22 | Show checkpoint progress below the reason and clear it when the attempt ends | yes | Tickets · Row |
| 405b2893 | Isolate pages across project, place and filter changes, including live patches during navigation | yes | Workspace · Lists |
| a19652a3 | Automatically retry a failed filter, return to a page or failed detail read, and say when planned | yes | Workspace · Lists and detail |
| 42978e78 / 09febfbf | Resume changed lists in parts of at most 30 reads, retain all loaded pages even with folded Triages | yes | Tickets · Paging |
| 09febfbf | Measure actual Triage height above virtual rows and retain the owner’s place | yes | Tickets · Scroll restoration |
| 09febfbf | Honor Load more at a background read boundary and clear denied lists | yes | Workspace · Paging |
| 908a96b9 | End a Quick Look preview once and release its file when its window closes | native only | Native preview coordinator for OS lifetime and lease |
| 1af8e020 / fb7ad961 | Declare local network use and show installed icon and advancing build identity | native only | Native signed bundle for OS permissions and identity |
| 4e641aa8 | Resume after a lock, wake or interrupted TLS handshake and retry a failed Reconnect | native only | Native Connection for transport and key availability |
| decbbaf8 | Distinguish locked, unavailable key, trust failure and transient invalid response | native only | Native Connection for trusted failure handling |
| decbbaf8 | Retry initial outage every ten seconds, cancel on editing and recheck only the connected origin on wake | native only | Native Connection for origin isolation |
| 06c7ff57 | Reuse a verified matching suite receipt for installation | native only | Native release tooling for signed build provenance |

### Browser, requests and approvals

| Source | Function | Web | Destination and boundary |
| --- | --- | --- | --- |
| e4e53142 | Open the private session, check access and clear data on revocation | yes | Browser Workspace · Session, native Connection on Mac |
| 9a55ee1c / b207e928 | Decode scoped projections in Wasm and page project information, taxonomy and effective policy independently | yes | Workspace · Project info |
| ace8c24d / 6cf1d1ab | Reconcile bounded live changes, preserve the last good page on a transient failure | yes | Workspace · Live updates |
| b207e928 | Inspect protected object metadata and preview supported image, audio and video formats | yes | File inspector, native verified leases on Mac |
| b207e928 | Download the exact permitted original without unloading the page | yes | File inspector, native export for Mac file custody |
| de3c097f | Offer basic answers only for eligible forms with live grants | yes | Needs You · Answer |
| de3c097f | Snooze or unsnooze an eligible request | yes | Needs You · Manage |
| de3c097f | Confirm cancellation of a request | yes | Needs You · Manage |
| de3c097f | Send ordinary ticket notes or messages to an explicit agent | yes | Ticket detail and Agents · Composer |
| de3c097f | Retry the exact unresolved request or explicitly discard its local intent, including after detail disappears | yes | Needs You · Unconfirmed action, native journal remains authoritative on Mac |
| de3c097f | Use the same frontend via browser and native adapters with scoped receipts | part | Workspace · Transport adapter, retire standalone shell only after host parity |
| ed13776e | Make a single preset and nonblank custom answer mutually exclusive | yes | Needs You · Choice |
| ed13776e | Update required-field and Not checked explanations as the owner types | yes | Needs You · Validation |
| ed13776e | Identify missing files and inspections and explain why Clarify or Cannot do is disabled | no | Needs You · Validation |
| ed13776e | Clear only committed answers, retain snoozed drafts and explain remaining work after partial response | part | Needs You · Drafts, native durable store for recovery |
| ed13776e | Close an item that left its filter, retaining unresolved actions, approval codes and pending receipts | part | Needs You · Selection, native approval sheet for codes |
| 6d137c26 | Approve an exact device key or scoped grant and retain the pairing receipt | native only | Native Needs You approval sheet for trusted identity |

### Media review and decision recovery

| Source | Function | Web | Destination and boundary |
| --- | --- | --- | --- |
| dfc9d2a8 / 40ddef34 | Keep media out of Needs You and open the project’s Media review tab | yes | Media review · Project navigation |
| c6238621 | Open first waiting type, round and item, or fall back to Open then Draft | part | Media review · Initial selection |
| c6238621 | Jump from count or alert to its waiting take and explain a missing or disabled destination | part | Media review · Navigation, native alert routing for OS delivery |
| c6238621 | Explain every disabled decision, publication, group and retry action | no | Media review · Action reasons |
| 6db7451f / e12dbc94 | Restore options once per visit, temporarily lift a hiding filter and offer its return | no | Media review · List options |
| 9465f09d | Preserve the owner’s chosen item through layout, paging and refresh | part | Media review · Selection |
| 6db7451f / 9465f09d | Coalesce relevant invalidations and distinguish ended, failed, reset and stale reads | part | Media review · Refresh |
| 2a985c01 / 7423365f | Auto-loop muted in-view takes at the stated rate, preserve sharp pixels and unload away from view | part | Media review · Cards with the shared player, native TakeCanvas fallback on Mac |
| 2a985c01 / 7423365f | Start earlier and new clips together or show a model sheet, name other references | part | Media review · Comparison, native clock for Mac sync |
| 2a985c01 / 7423365f | Honor Reduce Motion, pause the page and override playback per card | yes | Media review · Playback controls |
| 2a985c01 | Fit pictures before hiding decisions, support small windows and enlarged text | part | Media review · Responsive card |
| 2a985c01 | Start both ready players on a common host time on every Play together press | no | Native comparison inspector for player readiness and synchronized originals |
| 04567a96 / 7423365f | Display the latest advice with its reason, author fallback and note, distinguish advice from decision | part | Media review · Suggestion |
| 04567a96 | Prefill only empty fields, remove superseded suggestion text and preserve owner edits | no | Native MediaRoundDesk for draft provenance |
| 2cd0dd67 | Choose Keep or suggested action only for matching visible advice, otherwise send the owner’s own choice | no | Media review · Decision, native desk for exact signing |
| 2a985c01 | Mark verified moving evidence after a complete active visible loop, reset on interruption or replacement | no | Native inspection service for window and presentation proof |
| 04567a96 | Explain size, verification and playback failures and offer Retry only where useful | part | Media review · File status, native verification before delivery |
| 1efb00fb / 7423365f | Preserve the primary candidate slot, explain missing or unsupported files and prevent a reference impersonating it | yes | Media review · Piece ordering |
| 1efb00fb | Inspect the unavailable inline original explicitly before deciding | part | Native Closer look for verified file inspection |
| be6402bb | Share one round desk across cards, Closer look, group actions and every window | no | Native MediaRoundDesk for single ownership and serialized reads |
| 2cd0dd67 | Refresh other views after settlement and preserve newer typed text and picks | no | Native desk and journal for exact receipt reconciliation |
| be6402bb | Exclude and name unsettled items and owner drafts in group decisions | no | Native group sheet and desk for one pending state |
| f7462447 | Check receipt or retry the unchanged decision, release a proved never-arrived decision after revision change | no | Native journal for authenticated command status |
| 5ba8ad8c / 51a00010 | Retire deleted-round pending state on two authoritative missing results, including live updates | no | Native journal for ordered proof and cross-window notice |
| 5ba8ad8c / 51a00010 | Identify a received decision with expired receipt, retain owner text and avoid a second send | no | Native journal for authenticated expiry |
| 94d7326e | Distinguish closed round from changed manifest on refusal | no | Media review · Native refusal translation for signed commands |
| 3f280d33 / 40ddef34 | Count waiting reviews separately from items and gate tab visibility by type or waiting work | yes | Media review · Tab and help |
| 3f280d33 | Open still, non-loop comparison and image-slot generic rounds directly on a simple page | part | Media review · Picture round |
| 3f280d33 / 40ddef34 | Lay out candidates and approved picture in one row above the minimum width, otherwise two columns | yes | Media review · Picture grid |
| 00e3043b / 40ddef34 | Use distinct plain names or numbered candidates and consistent ordering | yes | Media review · Candidate labels |
| 4118c59e | Identify the suggested candidate to VoiceOver and allow one-press Pick in an open round | no | Media review · Candidate choice, native gesture and signing |
| 00e3043b | Show Next review, name hidden items, keep errors visible and offer Show all in Options | no | Media review · Options and navigation |
| 21b4fd9e | Order by title by default, open at the top except for targeted alerts, explain an empty round | part | Media review · Picture list |
| 3f280d33 | Count a verified still after one second even with Reduce Motion | no | Native inspection service for active dwell time |
| 21b4fd9e / d07ca217 | Play non-loop videos on request from a shared position, sound on the first, one playing card at a time | part | Native TakePlayers for sound, playback and inspection signals |
| 21b4fd9e | Stop departed videos until another press, keep animated images moving and retain text or audio list access | part | Media review · Mixed originals, native player on Mac |
| 7423365f | Bound concurrent loads, retry busy files, release stale stages and stop hidden-tab media | yes | Media review · Loading, native shared transfer queue on Mac |
| 40ddef34 | Scope waiting reviews to the project, hide stale tabs globally and follow resolved details | yes | Media review · Project tab |
| a40b0ae5 / 776bf90a | Order equal titles by ID and load cards taller than the viewport | yes | Media review · Picture list |
| 9817e8c3 / 776bf90a | Explain refused reads above the tabs, retry and avoid showing another list underneath | yes | Workspace · List errors |

### Preserved gaps from earlier cards

These shortcuts are recorded in the [Mac media contract](ui.md). They remain parity work even where the present app lacks them. Keep current equivalent actions available and record missing shortcuts in the owner comparison.

| Source | Function | Web | Destination and boundary |
| --- | --- | --- | --- |
| Mac media contract | Keep all recommendations | no | Media review · Native group preview for exact eligible decisions |
| Mac media contract | Show cards for missing directions | no | Media review · Cards and directions |
| Mac media contract | Open a details popover | no | Media review · Card details |
| Mac media contract | Reach ticket controls from a card | no | Media review · Linked ticket actions |
| Mac media contract | Withdraw by a second press | no | Media review · Native item actions for explicit withdrawal |
| Mac media contract | Decide in one press in a Draft | no | Media review · Native publish and decision flow, retain separate required confirmations |
