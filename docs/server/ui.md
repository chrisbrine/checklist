# Checklist desktop client

The owner can watch and edit work, capture tickets, answer requests, review
evidence and administer projects. Agents manage work through MCP. The server
owns records, policy, identity and authority. The 6 December 2026 parity
decision supersedes the narrower 1 December watcher design in the
[server plan](plan.md). See the [inventory](#current-app-inventory) and
[shared page contract](shared-mac-web.md) before replacing a view. The 25 December
cross-platform direction keeps the installed client responsible for trust,
drafts and decisions. Retain native playback until cold entry and independent
inspection pass the [card gates](shared-mac-web.md#measurement-contract).

## Shared pages and recovery

Navigation and direct links open the same [pages as the browser](shared-mac-web.md#one-implementation)
on first use and after an upgrade. Each window keeps its own navigation.
Use New Window to start an independent workspace. Reopen Last Workspace
restores the last closed route from the encrypted profile. A separate Quick
Capture panel can keep running without any open workspace. Its draft saves
text and warns before discarding file selections. Desktop settings control
the shortcut, tray or menu icon, notifications, text size and diagnostics.
The browser does not expose native controls.

The desktop validates the package and refuses changed assets before startup.
A failed connection offers retry. Saved edits and pending actions survive
retry. On Mac, a refused refresh is cleared before device reauthentication.
Only use Pair again with new approval for a lost or revoked hardware key.
The previous owner record is archived. The new signing identity uses a
separate encrypted profile. Old pending work must be reconciled before any
manual retry. Never replay it under a different identity.

Project Settings offers copyable MCP instructions. Desktop folder selection
checks the existing enrolled machine grant. Only an enrolled machine can
create or replace a binding. Creating a project does not bind a folder.

The inventory below describes required behavior, including historical Mac
features. See the [shared contract](shared-mac-web.md#one-implementation)
for the evidence boundary of the current release.

## Shared Tickets, Epics and Triages

The [shared pages](shared-tickets-design.md) keep their window’s project,
search, filters, expanded Triages and open records.
A ticket opened from an Epic stays on the Epics tab. Back returns to the
parent record. Close returns to the list. The place note keeps the scroll
anchor, pane width and selected section. Search text stays out of the place
note and the URL.

Open a Triage beside its list to see Tickets, Notes, Batches or History.
The ticket pane offers Ticket, Notes, Files and Work. Trash is read-only.
Use **Settings → Epics and Triages** to create a Triage. **Select** offers bulk
changes, Undo and Recover. The app checks the displayed IDs and revisions
and opens the form. Preview and Apply each require a deliberate press on
a native control. The journal and unsent notes stay with the app.

### Everyday actions in the shared workspace

The web and desktop workspace use the same controls and project permissions.
New workspaces open **Overview**. Direct links and saved routes take priority,
including an explicit All Tickets route. **Working now** shows recovery,
quiet and active tickets with the handler, resource waits and latest update
when available. Times change in place. **Agents** opens the roster in the
selected scope. The Overview project selection stays in window memory
while access lasts. Project totals expand on demand. Empty request and
history sections stay hidden. A request title previews it and **Respond**
opens the exact request in Needs You. An answer or approval takes a separate press.

In **Agents**, **Message** beside a current agent opens the conversation
composer. **Send note** beside a ticket addresses that session with the
ticket attached. On a ticket, **Write note** offers the participants, a
role or a named recipient. Direct sessions are checked again before sending.
Delivery options and attachments expand on demand. Closing a note with
attachments asks before dropping the file selection. A browser keeps unsent
text and routing choices in page memory for that project and destination.
A confirmed send clears the matching draft. Desktop keeps text in its
scoped draft store. This window restores the delivery choices only for
the exact saved version and text. When the recipient is unknown, such as
after a restart or an edit in another window, choose a recipient again
before sending a restored ticket note. A missing agent never silently
changes to all ticket participants.

**Settings** holds project and ticket creation, Epics and Triages. The
compact sidebar's **Workspace actions** includes search, archived projects
and Settings. Read-only access stays visible. Reconnecting and failed reads
still report their state.

**Settings → New ticket** or Command/Ctrl+N focuses the title. It starts in the selected writable project
and carries over the Epic selected in Tickets. The action in an Epic's menu opens
the same form with that Epic selected. Choose a different Epic by name or
expand the key and creation controls. Changing the kind shows the appropriate
starter fields. Ticket options summarize changes when closed. Restored
options, pasted files and dropped files reveal their controls. Submission
remains explicit.

**Answer in Needs You** on a ticket opens its specific pending request.
**Mark Ready** opens the readiness form.
Empty brief and acceptance sections stay out of the reading view. Editing
remains available from the ticket menu. In Activity, choose an event title
to open its ticket.
Devices and access are in Settings under Connections. Desktop signing, local
references and window management still require the desktop host.

## Shared Media review

Media review keeps the project, selected take and native drafts.
The shared page reads whole rounds,
including decided items, model sheets and past approved examples. It
refreshes the review types, round and review context as they change.
Older services can still show the waiting list.
When the connection drops, the window closes the page. After the reconnect the
page comes back to [the same round, filter, item and scroll position](web-client.md#the-place-after-a-dropped-connection).

In an open round the Mac draws the decision strip below the shared page.
It shows a small verified preview and the name on the card. While you
cannot decide yet, it says why. When the take is ready, it says nothing.
The target, basis and suggestion ID are in the tooltip of the name. To
read them in full, choose **More decisions › Verification info**. Inspection comes
from native playback or opening the verified original in **Closer look**.
A web preview by itself earns no credit. Use Play for a non-looping movie
or when Reduce Motion is on. If the preview cannot show all the files,
use **More decisions** to inspect them.

The strip always decides the take that you look at (CL-1023). When a
scroll rests, the take that shows the most of its pictures becomes the
selected one, and card, ribbon and strip name it. Of several whole takes
it is the one nearest to the middle of the window, at the start and the
end of the page the first and the last. Rows of List and the cells of
Directions follow the same rule. The page never scrolls because of it.
A click on a take, its picture or any control of its card selects it, as
do the keys, the ribbon and the step after a decision. That lasts until
you scroll and another take shows more of itself. Among whole takes your
own choice stays as long as it is whole.
Nothing is selected for you while you hold a button, write a note, or
have a menu, a dialog, **Details** or **Closer look** open. When you
leave a menu, a dialog, **Closer look** or an empty note, the page looks
again. A note that you began keeps its take until you scroll on or
choose another one. **Quick details**, the small window of one take,
closes as soon as you have scrolled on to another take. A scroll inside
it moves only the window. While a decision is being
sent, the page waits, and then goes on from where you are.

The strip also needs the version that it decides on the screen. When an agent
publishes a new one and **Details** or a direction still shows the one before,
because its read takes long or failed, the strip is locked until the new one is
drawn. **Show** leads out of that, from Directions to the cards.

**Details** and the strip always name the same take. A scroll of the takes
beside **Details** selects nothing. When another take becomes the selected
one, by a key, the ribbon, a press or the step after a decision, **Details**
closes. After **Close** the takes stay where they are. If another take shows
more of itself there than the selected one, the page goes back to that.

The buttons and their keys work only while the selected take is on the
screen, with a third of its pictures or more, or alone in **Details**.
Otherwise the strip says **Not on the screen.** and **Show** brings the
take back. While the page moves it says **Scrolling…**. A loop counts for
the inspection only when its take was on the screen all the time. A small
movement does not begin it again.

**Keep** signs the suggestion on display. The strip shows its text and
who gave it, so the selected card does not repeat them. **Details** still
has every suggestion. For a suggested picture,
**Keep · Pick 1 “Warm”** takes the place of the matching Pick button.
Use the arrows or S to change suggestions. Clicking in the note, pressing
Tab or N, or opening **More note text** leaves Keep available. Picking
another picture leaves the suggestion’s note behind. Editing the note
makes it your own, even if you restore the same words.

**More decisions** offers **Exclude…**. Choose it to reveal the Exclude
button and enter a reason. Only pressing the button records the choice.
Clearing a flag dismisses the flags for the take together. A draft first
shows the exact ready set. Publishing that set and deciding on a
published item require separate presses.

In the strip, K, A, C, L and the candidate numbers move focus to the
corresponding button. N focuses the note. With an empty note, C goes
there first. Command-Return in the field moves to the waiting choice.
After the control has settled for 400 ms, use Space or Return to act.
Automatic focus goes to the item name. On an already stable strip, one
click on a button works without first giving it keyboard focus.

A recorded decision offers **Withdraw**. **Done** acknowledges a recovered receipt.
Selecting or reloading the shared card cannot do that. After advancing, the previous
receipt stays for eight seconds and while hovered or focused. An uncertain
decision offers **Check receipt** and **Retry original**. All windows
use the same round desk and the same saved command. When the last item
is decided, one line says how many results are unsent, for example
**All 2 decided · 2 unsent**. The page has the count of each outcome.
Use **Send result to ticket…** before **Close round…**. A closed round
cannot send results. When there is nothing left to send, **Next round**
names the next waiting round. If none is waiting, **Create next round…**
opens the follow-up form.

The **Options** menu opens [Media administration](shared-workspace-pages.md#rare-media-sheets),
including New round, Review types and actions for the current round.
For example, **Link ticket** can link the round or the selected item.
**Closer look** opens the native inspector for the exact selected originals.
A file whose permit had ended, or whose transfer broke off, is read once more
by itself. The same holds for the attachments of a ticket and of a request, and
for a file that is handed out. The transfer cannot go on where it broke off.
So the inspector says that it reads the file again from the start, with its size
when it is known, and **Stop** ends that. If the second try fails too, it says
so and offers **Try again**. A refused, removed or changed file is not read
again, and no other version ever takes its place.
Past examples and unmatched comparisons give no inspection credit. The app checks the current record before opening a round form.
Only the native controls can submit changes.

With the shared page focused, **Find** (⌘F) searches the page, **Back** (⌘[)
returns from a detail to the list and **Refresh** (⌘R) updates the page.
On Activity, Find focuses **Search events and reasons**. On Agents, Project Info,
Media and administration pages it opens the Mac Find bar.
In Media, **Keep Selected** (⇧⌘K) and **Flag Selected** (⇧⌘F) focus the
corresponding native choice for the selected take or open **Closer look**.
Neither shortcut sends a decision. A separate press confirms the choice.
With an empty project list, **Settings → Storage** still shows installation
health, backups and retention. Project controls require a current project grant.
Copy, Paste, Close Window and the app’s text size commands still work.

A shared page never takes the keyboard from something that you use in the app.
A note, an answer, the Find bar and every other native text keep it through live
changes, decisions, closing menus and a reconnect. So do a button of the strip
that you have chosen, and a control that you reached with Tab. All else only
holds the keyboard for the window: the sidebar at the start or after a click in
it, and a strip that rests on its title. A page that opens takes it from there,
so its keys work at once. The page always moves its own place along, so a click
or Tab leads back to where you are. A strip that appears or changes by itself
leaves a field alone in which you type. After you sent an answer, the page goes
on to the next request and gets the keyboard. If you already type somewhere else
when the reply arrives, that field keeps it. If you have opened another request
by then, the page stays there. All shared pages use one web view class
with this rule (`MediaBrowser` in `ChecklistPageBrowser`). It uses a switch of
WebKit that has no public name, because the public ways come too late. If a
macOS does not have it, the app works as before and says so in its log
(`SharedPage`).

VoiceOver identifies the page. The page follows the
window’s appearance. Turning on Reduce Motion pauses playback, including
a take started on its own. **Play** and **Play all takes** still work
while Reduce Motion is on. Use **Closer look** to inspect a verified
original when the page cannot display its format.

## Package, bundle and transition

The 29–30 December 2026 owner direction and CL-1045 use the shared desktop
as the default Mac build. The duplicate SwiftUI targets are retired from
source. The Swift package builds bridge checks. The signed application
links the native bridge into the Rust executable.

### Shared desktop qualification

Run `apps/macos/scripts/check.sh` to check the working tree. The worktree
pin must match the built web package. The CLI and shared server crates
come from HEAD or the reviewed `CHECKLIST_MAC_BASE`. For a commit, run
`apps/macos/scripts/deploy_mac.sh <commit> --check-only`. Both routes stage
a disposable signed bundle. The compatibility flags `--desktop` and `--cli`
are optional. Only a reviewed commit can enter the installation route.
Check-only never quits or replaces the installed app.

For a signed owner-write test, start the
[disposable desktop service](../../apps/desktop/README.md#shared-form-and-upload-integration-test)
with its own PostgreSQL 19 cluster. Forward only its HTTPS listener to
`127.0.0.1:59837` on the Mac and set `CHECKLIST_MAC_FIXTURE_CA` to the
public fixture certificate when running the desktop check. The check uses
the same signed stage for both probes and the service test. It checks the
shared form, ticket read-back, attachment retry, request events, message
receipts, note drafts, project tabs and settings dialogs. The installer
refuses this test option. Stop the fixture and forward and retire the test
directory when the check ends.

The two Rust executables share the warm Mac Cargo workspace. Build arm64 and
x86_64 slices separately, then combine each pair. The app links a Swift bridge
for CryptoKit, the private owner store and AppKit. The app loads its web
directory and release digest from the signed bundle. A page cannot choose
either value. The smoke test uses an isolated HTTPS fixture and a temporary
identity. The independent local signing probe checks the existing key without
refreshing a session or sending anything to the server.

The Mac reads `serverOrigin` from its existing preferences. The pin and owner
record stay under `Application Support/org.checklist.app/OwnerPrivate`.
The account is bound to the origin, server, incarnation and authority epoch.
The bridge checks the issuer and generation and opens the sealed Secure Enclave
reference without interaction. Refresh rotation compares the prior credential
under the directory lock and preserves unrelated fields for rollback.
No Keychain password migration or replacement signing key is needed.
The encrypted desktop journal uses a separate 32-byte key in the private
store. Its account includes the installation, issuer, generation and signing
key fingerprint. If the desktop binding exists and its journal key is missing,
startup stops to protect the existing data.

The first successful connection imports pending Swift commands and drafts
once, leaving the source unchanged. Restore only compatible fields at their
original destinations. Retain ambiguous data for manual reconciliation.
Automated checks exercise isolated credentials, receipts and file sinks.
Verify actual prompts, notification clicks, file panels, Finder delivery,
shortcut conflicts and quit during editing on physical systems. Native
media sight, visible dwell, decision handoff, playback timing and equivalent
recovery on matching client fixtures still require separate evidence.

### Installation safeguards

- Production uses `/Applications/Checklist.app`, bundle ID `org.checklist.app`
  and executable `ChecklistApp`. The bundle also ships the signed Rust
  `Contents/MacOS/checklist` CLI and machine-host entry point. It ships no
  `ChecklistService`, embedded database driver or local database.
- Build both universal products in the fixed Mac Cargo lane. Keep the macOS
  14 minimum. Test signing controls on supported hardware.
- Use the leased deployment driver and verified product digests. Sign nested CLI code before the app. Verify
  the signed app's private file store and device-only Secure Enclave key.
  A team-signed production install requires a matching team-signed replacement.
- In phases 5–8, use a distinct development bundle ID, app data root,
  preferences, endpoint and machine-host registration with disposable servers
  and synthetic projects.
- In phase 9, run the exact production-signed bundle with its production ID
  and entitlements on an isolated supported Mac or test account. That environment
  must have no access to the working installation, its service or store, its
  credential files or its host registrations. Use clean credentials, a disposable
  server and synthetic projects. Exercise owner pairing, a presence-bound signed
  write, private credential access across relaunch and wrong-origin refusal on that bundle.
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

Give each workspace window its own navigation, filters, selection and capture
draft. Share the connection, event stream and command journal. Reopen the last
workspace only within its installation and grants. Keep a toggleable sidebar,
a list and a nonmodal detail pane that can overlay the list. Back returns to
the previous detail and Close
restores focus to the opening row. Check both keyboard and large-text use
at 1100×740 and 900×650. Use stable project/entity IDs for selection and links.
Show loading, stale, empty, denied and missing states in place. Keep cursor paging
and manual Refresh.

### Tickets

Keep **Overview** and **All Tickets** as separate destinations. A project
opens **Tickets**. Keep **Epics** and the conditional **Media review** tab.
Search across the selected scope. Filter by status,
tags, Epic or Triage. Show Done and archived records on request. Archived
projects are browsable from a collapsed group.

Show the actual ticket status category and use the server's counts. **Active**
contains only tickets with an active status. A row held by an active attempt also
shows that attempt's resource wait as a "Waiting: …" pill and a one-line progress
preview below any status reason. Both come from the server row, clear when the
attempt ends, and never move the ticket between sections or change counts (CL-734). Follow the server's list order and
expand Triage rows inline in Tickets. Show each Triage's name, current
orchestrator or Plan, and member statuses. Triage expansion never puts a
Queued or Review member into Active. Show Triage purpose, members, prior
membership and fixed batches in its detail. Joining a Triage never changes a
ticket's Epic.

```text
[Sidebar]                        [All Tickets or project]     [Search]
Overview                         [Tickets | Epics | Media review] [Filters]
All Tickets                      [Done / Archived]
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
Identity · workspace label · archive state              [Project Settings…]
Effective rules · statuses · tags · routing · retention
[Agents may change this project's rules and settings]   [Apply]
```

Project Settings lets the owner edit the name, future ticket key prefix, symbol
and accent through signed `project_edit`, and choose or clear an image through
signed `project_icon_import` and `project_icon_clear`. Each command uses the
current project revision. Agents can also use those commands within their
project grants and effective policy. An image requires an authorized read of the
stored icon. Use the selected symbol and accent when the image is unavailable.

Use `GET /v1/projects/{project_id}/settings`, `/policy` and `/taxonomy` under
the same project path. Project info shows effective values. Project Settings
retains editing, previews and revision checks. Only the trusted owner app can
change the `agent_rule_changes` switch. Submit that field through signed
`project_settings_save` with the existing revision preconditions and field-level
auth. The server copies the complete current policy and records the new switch
value in its next revision. A revision exposes the same policy while current and
after a later save.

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
Preview or exact comparison       [Mark inspected when requested, not for media]
```

A media original has no Mark inspected button. On the Media review page a picture
counts after one watched loop, and in the closer look the opened verified original
counts. A file that fails verification stays unmarked.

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
```

```text
Media review (1)      [Review type]  1 review waits for your decision, with 4 items
[Round status] [Round]            [Refresh round] [Actions] [Pause all takes]
Grub · Gather · South-east · Take 1   Pending               [Closer look…]
[New take, plays in a loop]  [Earlier take or model sheet]
Hint. Accept suggested by Robin. Keep it or change it.
[Decision note]
[Keep] [Accept (suggested)] [Changes requested] [Needs look]
(i) Watch one full loop of “New take”.

A review of still pictures (CL-876)
Card fronts: pick a look                                             [Options]
Goblin   Pending                                            [Closer look…]
[Old master oils] [Painted theater] [Storybook watercolor] [Approved image]
[Decision note]
[Pick Old master oils] [Pick Painted theater] [Pick Storybook watercolor]
[Changes requested] [Needs look]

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
approvals. Show Your Tickets and its assigned-work count separately from the
server’s actionable inbox count. Retain the independent Dock badge preference
and its combined attention count. Preserve the workspace compatibility
projection for existing callers.

Media decisions do not appear in Needs You or its count (owner direction,
22 December 2026; CL-811). They live in the project's Media review tab. The tab
shows how many reviews of that project wait for the owner, not how many items they
have (owner, 24 December 2026; CL-876). Its help text also names the number of items.
The Mac reads
them from `owner_inbox_kind=media`, which covers every visible project, and
keeps the rows of the selected project.

One rule decides which changes concern media (CL-817,
`ProjectionInvalidationRules.changesMedia`): a media record, the project, a human
request, a grant, a change without an entity family, or one of a family that the
Mac does not know. Such a change of the project ends its running media reads, and
the Mac reads again. Any other change does neither. Each window reads the media
types and the count after such a change. Changes less than half a second apart
cause one read, and steady changes one read every two seconds. A reconnect or a
stream reset reads once. A read that a change ended is not a failure, also when its
reply had just arrived: the tab and the open round stay, and the read runs again.
After a read that failed, the next change of any kind repeats it. When the list
changes between two of its pages, the Mac reads it once more. An open round follows
the same changes, so a changed title of its linked ticket appears only with the next
media change or Refresh.

A review that opens also reads again after such a change. An original that opens
stops with "Information may be out of date", and the owner can open it again.

Media review opens the type and round of the first waiting take. It resolves
the type through `media_round_header` and selects the item in the item list or
marks its card. The list, the cards and the Cards and directions sheet share one
open item. An item that the owner chooses, also with Closer look, stays open
when more items load, the round reloads, a list option changes or the layout
switches. A saved list filter that hides the take is set aside for
this visit: the list says so, offers Use saved filter, and keeps the filter saved
when another list option changes. A filter that the owner picks during the visit
replaces it. On a list with more pages, `media_item_counts` with
`hidden_item_ids` tells whether the filter hides the take.

A visit reads the saved list options once. A failed read, a round that is missing for
a moment, Refresh, a decision or another layout changes neither the visit's filter nor
its open item. Another round or review type ends the visit. Coming back starts a new
one with the saved options. After another round, the take still counts as waiting when
the last count has it.

The count in the header opens the first waiting take again. A media alert opens
its own take the same way. When that take no longer waits, its round is not
available or its type is turned off, Media review says which and opens the next
one. With no waiting take, it starts on Open rounds, falls back to Draft when none
is open, and selects a single round by itself. When the server refuses the list,
the tab stays without a count and Media review names the failed read.

A round of still pictures opens on its own simple page (owner, 24 December 2026:
"It should be easy quick and minimal and simple"; CL-876). It covers `image_compare`
and `video_compare` layouts and `generic` types with an image slot. Looping takes with
the animation fields have the Cards layout below.

- The pictures of an item show at once, without a press. All takes and the approved
  picture stand in one row while each is at least 180 points wide, else in two columns.
- The page shows the round's title, the pictures and the decision. The pickers, the
  settings and the round's actions come with Options. Errors always show.
- In an open round, an item with several candidates has a Pick button for each that
  approves it with one press. A Draft offers its publication first, like other cards.
- Candidates go by their file names when those are plain words, such as
  `Painted theater.png`, and tell all of them apart. Else every candidate has its number.
  The order of names is the same on every card. The suggested one says so.
- When another review waits, Next review opens the one after the review on the screen.
- The page shows every item. A saved filter counts only while the options are open. There
  the page says that a filter is on and offers Show all.
- Videos that do not loop have a player with sound, up to 500 MB, 4K and ten minutes. Play
  waits until all videos of the card are ready and starts them together from one place.
  Only the first one has sound, and only one card plays at a time. A video that left the
  screen waits for a new press. A video that played counts as seen. GIFs move by themselves.
- The page starts at its title. An alert for one item brings that item into view.
- Items are in the order of their titles, unless the owner chose another one.
- A still picture never pauses, so Reduce Motion does not hold up its decision. The card
  has no Play button and no Keep button: the suggested choice does the same as Keep.
- A round without items says so. An agent creates a round before it adds the files.

Text and audio keep the item list.

The Cards layout is the page where the owner decides a round by scrolling (CL-824).
It follows the card rules of [media intake](../media-intake.md) (CL-421, CL-428):

- Each take in view plays by itself: without sound, in a loop, at its own rate, and
  with sharp pixels. The rate is the item's field that the layout names in
  `frame_rate_field_id` (without a name, `frame_rate`), else the layout's `frame_rate`,
  else the rate of the file. A take out of view releases its pictures.
- One comparison piece stands beside it at the same size: the first video reference,
  else the first picture. A video starts together with the take. Further references
  are small pictures in the same card.
- A take keeps its place also when the page cannot draw its file, or when the item came
  without one (CL-843). The place has the take's label and says why it has no picture. A
  file that can be opened names the way: Inspect original in the same card. The decision
  waits until it was opened. So an earlier take never stands alone in the place of the
  new one. Only the file in the layout's `primary_slot_id` keeps a place like that. Any
  other file without a picture, such as the sound of a clip, stays in the list. When the
  layout names no such slot, a file has a place without a picture only when nothing else
  of its candidate can be drawn. The web page follows the same rule, and both clients run the cases of
  `apps/macos/Tests/Shared/take-pieces.json`.
- Two pictures are up to 400 points wide at a content width of 828 points, and one
  picture is up to 512. They shrink, down to 200 points, before the decision leaves
  the screen. The controls of the round scroll away with the cards.
- The card shows the newest current suggestion with its reason, author and note. The
  server sends "Recorded worker" for an author without a name; the card then says
  "the agent that prepared this round".
- A suggestion fills in its note, and its candidate when there are several, once and
  only where the owner has nothing. What it filled in belongs to it: a corrected
  suggestion replaces it, and it leaves with a cleared suggestion or a replaced take.
  Its note argues for its own candidate, so it also leaves while the owner picks
  another one. What the owner typed stays. Only that is saved as an unsent note, so a
  suggestion alone never keeps an item out of a group decision.
- Every view signs what it shows. The suggestion's words and candidate belong to it only
  on the card that shows them. Closer look and the media form of Needs You show no
  suggestion, so what the owner writes or picks there is the owner's, also when it is
  the same. The same goes for the note on a card while the owner picks another candidate.
- Keep, or the suggested choice with an unchanged note and candidate, signs
  `media_adopt_suggestion` with the same checks and fences as `media_decide`. Any other
  choice, note or candidate signs `media_decide`. Clear flag signs
  `media_suggestion_dismiss`. The receipt of a decision needs no other step on the page.
- A take counts as inspected after its verified original drew one full loop, wholly
  in view, in the key or main window of the active app. A still picture counts after
  one second. A new target or fence needs a new loop. The card names what is missing,
  and the reason goes away by itself.
- A take that does not load, verify or play says why. A clip over a limit names the
  limit: 1,024 pixels on a side, 32 MB, 600 seconds, 36,000 frames. Retry appears only
  when another try can help. Otherwise the card points to Closer look.
- Pause all takes stops them all, and each card has its own Play. With Reduce Motion
  the page starts paused on the first frames.
- When the owner closes the window, the page removes its verified copies. It loads them
  again when the window opens.
- When a change ends a decision before it was sent, the card says so. It never signs
  again by itself. When the item changed before a press, nothing is signed, and the card
  says so until the next press, also when it already shows the current take.

One desk per round (`MediaRoundDesk`) keeps what its views share. The cards, Closer
look, the group decisions and every window of the app use the same one. The views only
draw its state and report presses.

- Notes: the desk reads the owner's unsent notes and picks once and keeps them by item.
  It saves one write after another, and each write changes only its own item in the
  latest record. A note that the owner types or empties in one view is at once the same
  in the others. When it cannot be saved, the card says so, and the desk tries again
  with the next change, also after the owner left the page.
- Reads: after a media change, Refresh round, a decision or closing Closer look, each
  item in view reads once more, and another one when it comes into view. A read that
  failed keeps its reason on the card until a read succeeds, and the next change
  repeats it. The answer of an earlier read never replaces the one of a later read.
- Decisions: an item has no open decision, one that is being sent, one without a final
  reply, or a recorded one with or without its receipt. While the reply is missing,
  every view says "Decision pending" and that it is not certain whether the server has
  the decision. It offers Check receipt, and no other decision of that item can be sent.
  The next change also looks for the reply. A refusal that arrives late frees the item
  again and gives its reason. A receipt that another view has already settled counts as
  settled. A recorded decision removes only the text and the pick that it signed. What
  the owner typed since then stays.
- A pending media decision ends only on proof from the Checklist server (never on an
  outage, 5xx, foreign 404/410, or while a send is in flight). The server takes a decision
  only for the round revision, item revision and context token that it was signed for,
  and none of them comes back.
  - Lost decision on a changed round: when one of the signed values has moved on and the
    server's own `NOT_FOUND` for the command comes after that, the item is free again,
    keeps the owner's note and says that the decision never arrived.
  - Lost decision on a deleted round: when the server gives its own `NOT_FOUND` for the
    round and then again for the command, the pending entry ends by itself across the
    card, Closer look, Needs You and the main window bar, saying that the round was
    deleted and the server does not have the last decision.
  - Expired receipt: when the server answers with its own HTTP 410 `COMMAND_RESULT_EXPIRED`
    (after 30 days, or at once after a deletion), proving that it held the command, the
    pending entry ends by itself with a true sentence that the server received the last
    decision and its receipt has expired.
  - While nothing has changed, Retry original decision sends the same command. If a retry
    is refused because the round changed or was deleted, the card automatically checks
    the receipt instead of staying pending on "The target changed".
- The lists of Needs You read again when a decision is recorded, also when its form was
  closed meanwhile, and when a receipt is acknowledged. A receipt that waits stands alone
  in its form, also when this Mac published the round.
- A group decision leaves out items with an unsent note and items whose last decision
  is not settled, and names both.

Closer look opens the item with every original, its details and the same decision.
Keep all recommendations, cards for missing directions, the details popover, the ticket
controls, withdrawing a decision with a second press and the one-press decision in a
Draft round of the CL-421, CL-422 and CL-428 cards are not in this app yet.

In the closer look, opening a verified original counts as inspecting it. Every disabled decision,
publication and retry button names its reason, including both Retry original
buttons after a relaunch, group decisions and the context reasons. The reasons
match what the client refuses to sign: a missing inspection, disposition,
candidate or note, a disposition that the item does not offer, and a decision
note or context reason over 4,000 characters, which is the server's limit. A
round direction can have 16,000 characters.

Desktop alerts read requests, waiting takes and assigned tickets. An older server
without the takes list answers 400 `INVALID_INPUT` or has no such route. Request
and ticket alerts then continue, and shown media alerts go away unless that server
still returns waiting takes in the request list. Any other failure of any list,
also a 400 with another code, changes no alert until the next read succeeds.

Keep a compact exact-target media verification detail for published items that
need an owner decision and ready items in Draft rounds whose adopted types set
`review_in_draft`. Reuse the file inspector and compare view for the selected item
and its references. Show target and context revisions and the previous decision.
Keep explicit approve, changes requested, needs look and other permitted
dispositions through signed `media_decide`. Use `media_item_get`,
`media_round_header` and `media_original_read` for the item and evidence.
Serve a bounded owner-only list and count of pending media decisions
as an additive workspace projection for records without a Human Request link.
Apply the same eligibility to both the list and count.

The first owner decision in an eligible Draft round publishes the ready set
before recording the decision. This owner path works under
`agent_rule_changes=owner_only`. Use `media_publication_preview` to show exactly
which round and ready items will be published, including their targets and
prospective review bases. Identify the single inspected item that will receive
the decision. Require the inspected Draft target to be in the preview. If project
context approval is required, present the exact context and obtain a separate
signed `media_context_approve`. Bind the displayed context ID and SHA-256, the
project revision, the Draft round ID and revision, and its observed context token.
When attention is pending, sign `media_context_reconcile` for the exact attention
set and current round token before refreshing the preview. The Draft item read
shows the prospective publication basis under the reconciled context. Refresh
the preview and require confirmation of any changed scope or basis and
inspection of any changed decision target.

Use separate owner admissions, challenges, signatures and journal entries for
publication and decision. Sign `media_round_publish` with the round revision,
observed context token and each confirmed item's ID, revision, Draft target ID
and prospective `review_basis_signature`. The token commits to the ordered
ready item and target revisions, and the server checks the complete ready set
under the project work fence. Wait for its committed result. Read
the current published item and round. Verify that the published target came
from that publication and descends from the inspected Draft target with the
confirmed basis. Sign
`media_decide` with the current round revision, context token, manifest ID and
digest, item revision, published target ID and review basis signature. If an
inspected target or decision basis changes, refuse the pending decision and
require a new inspection. Stale publication preconditions refuse the whole
publication.

Attachment originals in `media_item_get` identify the managed version protected
by the target's hold. Inspect that version through `attachment_read` with
`object_version`. Direct managed originals use `media_original_read`. Confirm
the version and digest of every required original before recording inspection.

After interruption, recover the original publication receipt and resume from
the exact published target if it committed. Recheck lineage and current
decision preconditions before obtaining the decision signature. If the decision
was already sent, recover its original receipt. Show a committed publication
with a pending decision as its own state. See the inventory and the
[media routes](api.md#media).

### Agents

Group actual enrolled sessions by computer. Show its label and last verified
contact. Use **Computer unknown** for retained sessions without a verified
machine link. Open a computer to page its sessions. Show the provider,
observation state and last observed time. **Include ended sessions** uses the
recorded state. A quiet session stays current until its recorded state changes.
All Projects can show an enrolled computer with no session. A project filter
shows only its eligible links. Labels and observations grant no authority.
Missing evidence leaves closure unknown.

Show each session's proof method in its detail. Use **Native delivery verified**
when its binding records exact native delivery and the matching isolated MCP reply. Use
**Verified launch · MCP pickup** for an independently attested launch that
receives server messages through authenticated MCP pickup. Label pickup as an
app-level fallback and preserve its existing receipt. Show **Diagnostics only**
when the broker cannot prove the conversation binding. Display native transport
outcome, proof receipt and ordinary message acknowledgment independently.

Show the verified runner, provider and build, approved workspace in authorized
project views, and the Checklist server origin as separate fields. If verified,
show the T3 server origin and environment/build separately from the runner and
Checklist server. Mark agent-supplied names, paths and URLs **Reported** and
unavailable observations **Unknown**. Reported location is display-only and
does not supply a route or thread link. Refresh observations on reconnect.
[Conversation binding](auth.md#machines-and-sessions)

Use the [Agents roster](api.md#agents-roster). For current work, open the
existing Tickets list filtered to the selected session's actual assignee ID.
The ticket detail shows its status, claim phase, current and prior attempts,
and health. Keep attempt and accepted-child progress separate from liveness
and known waits. Reuse the existing ticket reads for that detail.

#### Received and Send note

Select a session to see messages grouped by project and ticket. Put messages
without a ticket in **No ticket** under their project. Show sender, recorded
origin, time, kind, text and delivery evidence. Open a preview for the full
plain text. Use only evidence naming this exact recipient. Include protected
owner directions, answers, verdicts, takeover and handoff notices, health
notices and ordinary messages when their routing names the session. Preserve
separate receipts for repeat or fenced deliveries.

Show **Saved for pickup**, **Queued** and **Relayed** as recorded. Show held,
refused, fenced, failed or uncertain outcomes as recorded. **Received** means
this recipient explicitly acknowledged the delivery. Use **Unavailable**
when evidence is missing. Reading the view changes no receipt.

When the ticket goes to Done or canceled, collapse its group into read-only
**History**. Reopen the same group when the ticket reopens. Keep its messages
and receipt updates. Ticket-free groups stay independent of ticket status.
Use the [Received read](api.md#agents-received) and the existing app event
stream. Ticket status changes refresh the group even without a new message.

**Send note** chooses a currently eligible project for the selected session.
The note can stand alone or link an open ticket. Sending from an open group
prefills that ticket. Reuse the signed note composer and show the exact
recipient's result. Keep the draft on refusal. Bind it to the selected
session and generation, project and optional ticket. Require explicit
reselection after a destination change. A closed ticket stops its pending
send. Recover a lost response with its original admission. Workers use the
same communication records through MCP `message_send`.

### T3 Code on a ticket

**Start in T3** and **Open in T3** are hidden in this release. The server
returns no start binding or thread link in the ticket read. When the read
includes the approved T3 site origin, the client can show **Open T3 site**.
Agents open their own T3 conversations and use Checklist through the shared
MCP configuration and the approved broker. See [plan item 16](plan.md).

Display the specific unavailable, refused, failed or unknown reason from the
[adapter](api.md#t3-code-host-adapter). In MCP-only mode agents use the shim in
their own verified provider conversations. A note saved for pickup keeps its
receipt when native relay is unavailable. T3 never requires a change to the
Checklist ticket or decision workflow.

### Connection

The signed Mac app declares its local network use for ticket reads, live updates
and attachments. Each production upgrade advances the installed build number
while keeping the same app identifier and signing team.

If the app logs show “Local network prohibited” even though macOS allows access,
compare the UUIDs that `nesessionmanager` resolves for `org.checklist.app`
with `dwarfdump --uuid /Applications/Checklist.app/Contents/MacOS/ChecklistApp`.
An older copy can compete for the same permission even when Launch Services
prefers the installed app. Match any other UUID to its executable before
retiring a copy. Preserve inactive migration copies as verified archives and
leave the active app and its rollback in place. Confirm the app receives
HTTPS responses and sustained live updates. A CLI health check alone cannot
verify the app's connection.

Use the same Connection view on first run and from Settings. Enter the server
origin and show the current connection or pairing step. Show trust failure,
pairing required, resynchronizing, revoked and offline when they apply. Read
server identity, version and capability from `GET /v1/service`. Show the
installation designation here using `GET /v1/orchestrator`.

Show the origin and full public key fingerprint when pairing or approving a
device or machine. Use the signed approval in [auth](auth.md). Reconcile
pending commands before switching where possible. Keep unsent drafts under
their original installation until an explicit rebind.

## Current app inventory

On 6 December 2026 the owner said, “I did want an improved more minimal look
but I still wanted the old features. Never asked for any to be removed from
the app.” This supersedes the 1 December removal and agent-only assignments.
The [function map](shared-mac-web-functions.md) lists every 10A row and
subsequent additions, including gaps. It is the replacement checklist. This
summary groups actions by destination. A worker route never substitutes for an
owner control. Preserve each channel’s checks in the
[server manifest](api.md#route-manifest) and [product boundaries](../../AGENTS.md).

| Destination | Owner functions and limits to keep |
| --- | --- |
| Workspace | New Window and Reopen Last Workspace, independent navigation, sidebar and picker, keyboard traversal, Back, Close, focus, Refresh, text size and search. |
| Overview and Activity | Cross-project counts, working and quiet groups, recovery, reviews, completion digest and drill-down. Keep the separate paged project timeline with reasons and receipts. |
| Projects | Create, choose verified workspace, archive, restore and browse archived work. Binding requires the enrolled machine’s proof. |
| Capture | New Ticket, kinds, defaults, starters, inline Epic creation, files, durable drafts and receipts. Keep floating and menu-bar Quick Capture, global shortcut, clipboard, Dock and Finder drops. |
| Tickets | Active, Done, Canceled, Archived and Trash browsing, search, status, multi-tag, assignee, Epic and Triage filters, sorting, grouping, named personal and default views. |
| Bulk changes | Selection and eligibility, preview and apply status, tags, assignment, Epic, Triage and archive, exact skipped rows, receipts and Undo. |
| Triages | Inline and past groups, plans, purpose, orchestrator, member intervals, notes and delivery, frozen batch phase and lineage. Keep creation, edits, archive, restore, membership and atomic transitions. Prepare orchestration for an eligible session. Keep signed finish where permitted. Frozen batch execution stays with workers. |
| Epics | Search and archive filters, progress, create, edit, detail, members and confirmed moves preserving the primary Epic. |
| Ticket detail | Edit fields, status, priority, reasons, assignment, readiness, cancel, reopen, completion, archive, restore, cleanup preview, links, duplicate redirects and prerequisite gates. Keep Trash history. The old Trash mutation buttons had already retired and the purge contract had no owner panel. |
| Notes and files | Scoped mentions, audience, owner direction, attachments, correction, retraction, history and delivery evidence. Keep file add/update, paste, picker, reference, relink and managed copy with machine proof when needed. |
| Inspector | Styled and raw text, rich sources, tables, charts, still and animated images, sprite controls, exact versions, comparisons, originals, Quick Look, Open in and verified source reveal. |
| Work and sessions | History, checkpoint, health and recovery, owner claim/start, release, acknowledgment and submission with exact held authority. Keep provider readiness, signed session allow/revoke, continuation, copy and explicit app opening. Unsupported historical manual access confers no authority. |
| Review | Requirements, prepared reviewer instructions and retry, previous and current targets, verdicts, findings, reasoned waiver, release, reports, tests, playtest evidence and gated completion. Independent verdicts require an eligible independent reviewer. |
| Needs You | Requests and Your Tickets, counts, snoozed and previous answers, partial, custom, check, file and comparison forms, clarification, cannot do, cancellation, owner verification and approvals. Keep media decisions on Media review. |
| Agents | Roster, proof, current work, Received, scoped Send note and explicit native computer actions. Viewing grants no rights. Keep unsupported T3 start and open actions disabled. |
| Project Settings | Identity and managed icons, Work, Storage, briefs, pins, policy previews, routing, gates, health, templates, defaults, statuses, tags and archive settings. Keep the signed owner-only rule switch. |
| General Settings and Connection | Server, pairing, designation and revocation, version, session help, desktop alert routing, Dock badge, diagnostics export and Finder access to Mac client data. The retired SQLite store controls remain historical. |
| Storage | Backup health and failure links, catalog settlement, create, progress, verified export, restore preview, retention, pin and prune, protected copies, cleanup settings, receipts, cancel, retry and Undo archive. Restore uses verified server backup identity. |
| Media workspace | Review types, starters, adoption, rename, retirement, retained history, Draft creation, item creation, intake, import, publishing, linked tickets and list settings. |
| Media decisions | Cards, stills, exact comparison, directions grid, synchronized playback, Closer look, examples, context, suggestions, adoption, dismissal, bulk preview and recovery, individual decisions and withdrawal. Preserve the shortcut gaps listed above until resolved. |
| Media follow-up | Readiness, close, cancel, archive, eligible deletion, successor selection, result delivery to linked tickets, rework and each receipt. |

Media MCP writes require an eligible enrolled worker in the selected project and
keep their method-specific state, revision and content guards. In particular,
type creation/adoption, round publication/finish/successor and rework creation
refuse under `agent_rule_changes=owner_only`. `media_rework_preview` is a scoped
read with no write authority. Keep all decision and administration history.

The cancelled personal-assistant features stay disabled. Agents displays actual
machines and sessions, with no named assistant directory, subscription controls
or general enrollment through a provider display record.

### Codex composer fallback

Ticket detail offers the draft action when the exact open ticket has a current
`unavailable`, `refused` or `failed` Codex attempt. The signed preparation
binds the selected ticket, revision and attempt. Opening the draft is a separate
action and the owner presses Send in Codex with the ticket's enrolled workspace
selected. The app shows a Send receipt after a verified native observation. The
draft's reference helps correlate that observation. The new conversation attaches
its own context through MCP. Assignment and claim still use their ordinary
commands. [Native handoff contract](api.md#codex-ticket-handoff)

## Live updates, recovery and memory

- Use one application SSE stream. Bootstrap the snapshot and scoped cursor
  together. On a relevant change revalidate visible reads and mark hidden
  views dirty. Coalesce changes for up to 200 ms and advance the applied
  cursor only after reconciliation. Repeated invalidation is safe. Reconnect
  using the last applied opaque `Last-Event-ID`.
- On the shared desktop, `ready` can show Connected after initial sync or replay
  once the visible reads are current, even when nothing has changed. Going
  offline or suspending the stream clears Connected immediately. On return,
  a delayed or failed read keeps it clear until reconciliation succeeds.
  A successful retry restores Connected on a live stream without another event.
  Each complete `: heartbeat` comment from the
  service keeps the native stream and the page alive. Neither signal creates a
  local change or advances the view sequence. The host keeps service cursors
  private. It allows 45 s to open or receive a frame and waits 2 s to reopen
  an interrupted stream that had delivered frames. The page resubscribes
  after 55 s of bridge silence, including a lost subscription reply. The
  browser keeps its 35 s idle limit.
- The reconnect loop ends only when the owner must act: an untrusted
  certificate, a changed installation identity, a credential file of another
  installation, revoked access or required pairing. It tries again after every
  other failure, including HTTP 408, 429 and server errors. A cut TLS
  handshake is an outage, not an untrusted certificate.
- While the Mac is locked the app shows "Waiting for this Mac to unlock to
  reconnect." Unlock, wake and Reconnect start the next attempt at once.
  App activation also retries a paused connection, including a certificate
  failure. Returning to a healthy window keeps its connection and ticket
  list in place. The [shared list](web-client.md#long-lists) rechecks
  visible data when the window comes back into view.
- When the first connection fails because the server cannot be reached, the app
  tries again every 10 s until the owner edits the server address.
- Use an ephemeral `URLSession` with shared HTTP caching disabled. Retain at
  most 8 MiB of reusable in-memory projection data for current views. A 304
  applies only to the same origin, installation, incarnation, issuer, scope,
  generation and query. Keep cursor pages in transient view state and bound
  their memory separately. Follow `no-store` and keep proofs and live
  capabilities out of projection memory.
- On disconnect mark the view stale and pause writes. On reset discard
  affected pages and reload from bootstrap. Stop on auth refusal until
  refreshed or reauthenticated. Hide revoked rows and release their previews.
  Cancel reads on selection or identity change and discard obsolete responses.
- Keep bounded local drafts and pending command records. Bind them to
  installation, incarnation, owner issuer, project and exact form or target.
  Protect drafts and keep proofs separate from view state. Check current
  revisions before send. Persist the original command ID and admission proof
  before sending and recover by that pair. Keep uncertainty on the original
  intent.

- App process physical-footprint targets are below 100 MiB steady and 180 MiB
  peak during the watcher and one bounded preview. Release evidence samples
  once per second, after a 2-minute warmup for 10 minutes, with 10,000 tickets,
  20 computers, 200 sessions, list/detail switching, SSE reconnect and a
  bounded preview. Record startup and the test peak. Measure Quick Look or
  external processes separately. Compare the app process to the app target and
  the server to its own budget. See [cache and memory](cache.md).

## Client pre-setup

### Mac app and owner pairing

Pre-fill `https://checklist.nalgrove.home.arpa:8443` and allow one explicit HTTPS
origin override. Use system TLS verification with the installed Fleet CA.
Accept only an origin. Pairing and authenticated requests must stay on it.
The URL selects an endpoint. Pairing and proof follow [auth](auth.md#owner-devices)
and [command recovery](api.md#command-identity-and-recovery). Keep the
refresh credential in the private owner device record. Require user presence for owner signing and
owner refresh in the first release.

### Mac CLI, Claude Desktop, Codex and machine host

The CLI, shim and host use the same public deployment origin. `--server`
sets an explicit HTTPS origin; selecting it never reuses another origin's
enrollment. At approved cutover manage just the selected provider configs'
`checklist` entry. Preserve unrelated entries and retain the previous entry
or absence for rollback. Stop on an unexpected conflict.

Claude Desktop entry in `~/Library/Application Support/Claude/claude_desktop_config.json`
under `mcpServers`:

```json
{
  "checklist": {
    "command": "/Applications/Checklist.app/Contents/MacOS/checklist",
    "args": ["--server", "https://checklist.nalgrove.home.arpa:8443", "mcp"]
  }
}
```

Codex entry in the active config, normally `~/.codex/config.toml`:

```toml
[mcp_servers.checklist]
command = "/Applications/Checklist.app/Contents/MacOS/checklist"
args = ["--server", "https://checklist.nalgrove.home.arpa:8443", "mcp"]
```

Install one separately enrolled signed machine host as a LaunchAgent in the
authorized Mac user session. Use outbound HTTPS and the
[broker pairing and identity checks](auth.md#machines-and-sessions). The
shim discovers the provider conversation, speaks local stdio and forwards
typed MCP calls to `/mcp`. Keep diagnostics on stderr. The host leases only
its own work.

Sources checked 1 December 2026. [Claude Desktop MCP configuration](https://py.sdk.modelcontextprotocol.io/get-started/real-host/).
[Codex MCP configuration](https://learn.chatgpt.com/docs/extend/mcp?surface=cli#configure-with-configtoml).

### Nalgrove agent containers

In phase 8 put the pinned Linux CLI at `/usr/local/bin/checklist` in the
disposable Fleet qualification image. Use its own read-only `/shared` mount,
broker, machine enrollment and Claude Code and Codex profiles. Add this entry
under `mcpServers` in its `shared/mcp.json`:

```json
{
  "checklist": {
    "type": "stdio",
    "command": "/usr/local/bin/checklist",
    "args": ["--server", "https://checklist.nalgrove.home.arpa:8443", "mcp"]
  }
}
```

The existing Fleet entrypoint installs Claude Code entries and generates Codex
TOML from the shared file. Give T3's two backing providers those same entries.
Use the approved trust bundle and the normal broker identity checks. Put no
key or pairing code in the image, entry, environment or arguments.

Phase 8 qualifies both backing providers inside T3 and in ordinary agent
containers using the same shim. Check Caddy TLS and route scope, actual
discovery, authorized claim and submit, and refusal without a verified
binding. Use the [broker enrollment](auth.md#machines-and-sessions) and
[deployment boundary](architecture.md#network-route-and-log-boundary).
Production activation is part of approved phase 10. Restore the former
entry or its absence on rollback and verify discovery after the affected
containers restart.

## External issue integrations

In **Settings → Integrations**, the owner can manage accounts and existing links, set the check interval and run checks. The Mac app offers OAuth first for GitHub and Sentry. If the server lacks a registration, enter a public OAuth client ID for this sign-in. After authorization the Mac shows accessible organizations and pages of repositories or Sentry projects without selecting one. Pasted credentials are staged once and stay out of drafts and the command journal.

To [link a source to a project](../project-integration-selection.md), open **Project Settings → Work → Integrations → Add link…**. Choose the account, organization or personal owner, then the repository or Sentry project. Preview the import and choose **Save link** to confirm.

Tickets show a source badge and an **External item** card. The Source filter uses the server’s `sources` facet. See [integration presentation](../external-integrations.md#76-ui-presentation-contract-cl-756--cl-757).
