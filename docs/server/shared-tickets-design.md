# Shared Tickets, Epics and Triages

The design, the read contract and the ticket split for the shared pages of tickets, Epics and Triages on the web, on the Mac and later on Windows.

| | |
| --- | --- |
| Ticket | CL-900 "Design shared Tickets, Epics, and Triages UI, host/read contract, and parallel ticket split (CL-864)", in CL-T170 "Pass 42 · One shared version for web and Mac" |
| Prepares | CL-864 "Work with tickets, Epics and Triages on shared pages on the Mac: lists, details and the daily changes" |
| Builds on | [Architecture and security rules](shared-mac-web.md) (CL-857), [design tokens and building blocks](shared-ui-design.md) (CL-891), [host, strip and modules of Needs You](shared-needs-you.md) (CL-899), [function map](shared-mac-web-functions.md), [web client](web-client.md), [Mac contract](ui.md). Where this page and CL-857 differ, CL-857 wins. For the Mac host, CL-899 wins |
| Status | A design. It changes no product code, removes no function and authorizes no release. No prototype was drawn, so sizes in this page are targets that the tickets must measure |
| Gate | CL-864 needs the owner's yes of CL-862 "Let the owner compare the shared Media review page with the native one, and get a yes or no for the rest". None of the tickets below starts before that, and their shared parts start after [the tickets of CL-863](#order-in-practice) |

Code facts come from local `main` at `5ca62b89` on 26 December 2026.

## The design in eight decisions

1. **The list is the page.** One line for each ticket. A second line appears only when something needs to be said about it.
2. **A section says the status once.** Rows under "Review · 6" do not repeat "Review".
3. **One pane, no empty column.** The details open beside the list and stay open while you go through it. With nothing open, the list has the whole width.
4. **Press the fact to change it.** Status, priority, tags, assignee and Epic are changed where they are shown. Two presses replace five or six.
5. **One ticket, one strip.** On the desktop a native strip at the bottom names the open ticket and holds the note field, the receipt and Undo. It is the strip of Media review and Needs You, with their controls and their rules.
6. **The page asks, the app signs.** The page can only name a displayed ticket and a kind of change. Everything that changes something is drawn, checked and signed by native code.
7. **The native forms stay.** The app's sheets for editing, archiving, bulk changes, groups and reviews already work and keep their drafts. The page opens them at the right ticket. They are not built a second time.
8. **IDs, digests and revisions live in Details.** No list, header or note shows one.

## Page layout

### Panes

The three layouts of the [design system](shared-ui-design.md#room-three-layouts) apply. Widths are for text at 100 percent.

| Layout | Container | Nothing open | A ticket, Epic or Triage open |
| --- | --- | --- | --- |
| Spacious | 73.3rem and wider | Places · list at full width | Places · list · details (at least 26rem, at most 44rem) |
| Compact | 48 to 73.3rem | Icon rail · list | Icon rail · list, with the details over it from the right. A strip of the list stays visible and closes the details when pressed |
| Narrow | Under 48rem | List | Details alone, with Back |

- On the Mac the native sidebar and tabs stay. The host opens the page with `chrome: "host"`, and the page starts at the search field.
- The border between list and details can be dragged and moved with the arrow keys. It is a `separator` with `aria-valuenow`. The window remembers it.
- **Another row** in the list replaces the open ticket with one press. The Mac app needs two today, because its list is off while a ticket is open.
- **A press on an empty part of the list** closes the details, as today (row 117). Text that was typed is safe, because it lives in the native draft or in the page's form memory.
- The list and the details are containers of their own. A row therefore adapts when the details open, and also at 180 percent text.

### The list

```text
Search tickets…                 Filter   View ▾   Select              New ticket…
All 115   Active 4   Review 6   Ready 20   Blocked 3   Queued 60   Parked 10   Draft 12      Open | Closed | Trash

Triages · 3
▸ CL-T170  Pass 42 · One shared version for web and Mac       Painter   ◐ 2  ◉ 1  ○ 6   ›
▾ CL-T168  Release checks                                     Plan      ○ 4             ›
    Queued · 4
    ○ CL-881  Keep the owner's place in long lists                           Robin   3h

Active · 1
◐ CL-900  Design shared Tickets, Epics and Triages             ↑ High        Painter   20m
          Waiting: capture window · Draft is written, links are checked
Blocked · 1
◆ CL-864  Work with tickets, Epics and Triages on shared pages                           3d
          Waits for CL-862
```

| Part | Rule |
| --- | --- |
| State | Shape and color at the left. The section gives the word. With the grouping Epic or None the word stands in the row. A custom status whose name differs from its section shows its name |
| Key | Monospace, `--ink-3`. It is the third thing to read, not the first |
| Title | One line with an ellipsis in the list, whole in the details. Two lines in the narrow layout |
| Priority | Only Urgent and High, as an arrow with the word. Normal, Low and None show nothing in the row |
| Kind | Only Bug, as a small sign with the hidden word "Bug". Other kinds are in the details |
| Assignee | The current handler, else the planned one in quieter ink. "You" for the owner. Nothing when there is none |
| Age | Since it entered its Triage, else since it was created. The full date is in the accessible name |
| Tags, Epic, project | Not in the row by default, because the filter and the grouping show them. **View** can turn each one on. In All Tickets the project is on |
| Second line | One line. In this order, joined by " · ": needs you, blocked by, reason of the status, wait, progress. All of it is in the details |

**Heights.** A row has one of two heights, 2.3rem or 3.5rem, and the data alone decides which. The page can place rows outside the window exactly, also inside open Triages. Today the web counts every row as 46 px and draws all members of an open Triage.

**Narrow and touch.** Under 48rem a row has the title in two lines, then key, assignee and age. **Filter**, **View** and the pills stay above the list, and the pills wrap. Every target is at least 44 px high for a coarse pointer.

**A held list.** While the pointer is over the list, a row has the focus or Select is on, no row moves. Text inside rows still updates. A quiet line says "6 changes · Show". This is `heldPage` of the Mac app.

### Colors and signs of a ticket state

The [state rule](shared-ui-design.md#states) holds: a shape, a word and a color together. Only existing tokens are used.

| State | Shape | Token | New sign in `glyphs.js` |
| --- | --- | --- | --- |
| Active | Half-filled disc | `--accept` | `active` |
| Review | Eye | `--look` | Present |
| Ready | Ring with a dot | `--accept` | `ready` |
| Queued | Empty ring | `--wait` | Present |
| Blocked | Filled diamond with mark | `--change` | Present |
| Parked | Two bars | `--stale` | `parked` |
| Draft | Dashed ring | `--wait` | Present |
| Done | Filled disc with check | `--wait` | Present, in gray |
| Canceled | Ring with bar | `--out` | Present |

Done is gray on purpose. A finished ticket must not attract the eye more than an active one.

**Contrast, computed from `tokens.css`** for text on `bench`, `sheet`, `well` and the selected row (`accent-soft`):

| | Lowest in light | Lowest in dark |
| --- | --- | --- |
| `--ink`, `--ink-2` | 6.90 | 6.71 |
| `--accept`, `--look`, `--change`, `--stale`, `--wait` | 5.33 | 6.01 |
| `--accent`, `--danger` | 5.33 | 5.56 |
| `--ink-3`, `--out` | 4.90 | **4.43 on a selected row**, else 5.92 |

So one rule is added: **on a selected row, `--ink-3` becomes `--ink-2` and `--out` becomes `--wait`.** Without it the small text of a selected row fails 4.5 in dark mode, as it does in the present web list.

### Filter, View and Select

| Control | Content | Presses |
| --- | --- | --- |
| State pills | One for each state that has tickets, with its count. A press filters, a second one ends it | 1 |
| Open, Closed, Trash | Closed adds the pills Done, Canceled and Archived. Trash has no pills | 1 |
| **Filter** popover | Status (states, Parked as one, every custom status), Tags with Any, All or None, Planned assignee, Current handler, Epic, Triage. Long lists have a search field. The popover stays open for several choices | 2 |
| Active filters | One removable word each below the search, for example "Tag: Audio or Art ✕". **Clear all** at the end | 1 |
| **View** popover | Saved views, Save this view…, Update, Remove…, Group by, Sort by, Show in rows, Use project defaults | 2 |
| **Select** | Turns on checkboxes. ⌘-press and ⇧-press on a row do it without the button. The bar then says "12 selected", with Select shown, Clear and the [bulk actions](#bulk-changes) | 1 |

- Search runs while you type, 300 ms after the last key, and ignores an older answer. Key, title, brief and notes are searched by the server as today.
- A status, tag, worker, Epic or Triage of one project, chosen in All Tickets, opens that project. The page says so in the popover.
- The present "Assignee" text field of the web goes away. The server compares its text with exact session IDs, so a typed name finds nothing. The popover offers names instead.
- **The address has a limit.** Search and filter share `TARGET_BYTES` (16,384 bytes) with the path. The page computes the length before it sends. When a choice does not fit, it is not taken, and the page says "Too many filters for this list. Remove one first."

### The details

```text
CL-864                                                       ‹ ›   ⋯   ✕
Work with tickets, Epics and Triages on shared pages

◆ Blocked   ↑ High   Assign…   Ticket capture and daily work   Tag…
Waits for CL-862 "Let the owner compare the shared Media review page…"   [Open CL-862]

Ticket   Notes 12   Files 4   Work 2

Brief
…
Acceptance
1. …
Links
Waits for   ◉ CL-862  Let the owner compare…
Part of     CL-T170  Pass 42 · One shared version for web and Mac
Details ▸
```

| Part | Rule |
| --- | --- |
| Head | Key, title, previous and next, **⋯** and close. A press on the key copies it on the desktop |
| Fact line | State, priority, assignee, Epic, tags. On the desktop each is a button, and an empty one reads "Assign…" or "Tag…". In a browser each is plain text, and an empty one is left out |
| Next step | One sentence and at most one button, see [below](#the-next-step) |
| Four parts | **Ticket**, **Notes**, **Files**, **Work**, with counts. They are the four panels of the Mac app, so a restored window opens the same one |
| Ticket | Attention, brief, acceptance, open requests, links, then **Details** |
| Details, folded | Kind, dates, reason of the status with its author, revision, IDs. **Copy** on each ID |
| ⋯ | Edit…, Links…, Archive…, Copy key, Open project settings, Show in the native page. Removing commands come last, in `--danger` |

A Triage and an Epic open in the same pane with the same head. Back goes through the opened records, at most 16, as `WatchNavigation` does.

#### The next step

One pure rule in `checklist-web-core` (`ticketNextStep`) picks the first line that applies. The browser shows the sentence without a button.

| When | Sentence | Button on the desktop |
| --- | --- | --- |
| The owner has an open request | "A question waits for you." | **Answer in Needs You** |
| Trash | "This ticket is in Trash." | None |
| Archived | "Archived on 3 December." | Unarchive… |
| Replaced by another ticket | "This is a duplicate of CL-12." | **Open CL-12** |
| Closed | "Done on 24 December." | Reopen… |
| Draft with a brief | "Not ready for pickup yet." | **Mark Ready** |
| Draft without a brief | "Write a brief before this can start." | **Edit…** |
| A required prerequisite is open | "Waits for CL-862 …" | **Open CL-862** |
| The owner holds the claim | "You are working on this." | **Submit evidence…** |
| The holder has given no sign for the project's limit | "No sign of Painter for 40 minutes." | **Check stopped work…** |
| Someone works on it | "Painter works on this." with the wait and progress | None |
| Assigned to the owner and free to start | "Yours to start." | **Start my work** |
| Held for a release set | "Held for release set R12." | None |
| A review gate is open | "Waits for a review." | Prepare review… |
| Every gate has passed | "Ready to complete." | **Check and complete…** |
| Ready and free | "Ready for pickup." | None |
| Anything else | The reason of the status, or nothing | None |

A quiet holder is never called stopped. Only the check can prove that, and silence never frees a claim. **Check and complete…** also stays under Work whatever the sentence says, as in the Mac app.

The host decides again whether the change is possible. The rule only picks what is shown.

### Say each thing once

CL-897 set this standard for Media review. For tickets it means:

- The title stands in the head of the details, not again in the body.
- The state stands in the fact line. The next step does not repeat the word.
- A note shows its author and time once. Purpose, reply state and delivery are small words behind the time, and only when they say more than the default.
- Attempts show the current one open and earlier ones as one line each.
- Facts without a value are left out. "None", "Nobody", "Unassigned" and "No tags" are not printed.
- SHA-256 values, manifest IDs, object versions, session IDs and policy revisions stand only under **Details** or **Verification info**. The present web page prints them on the ticket and on its attempts, links, files and reviews.
- **No information is only in a tooltip.** The Mac host removes `title` from every element, so that no tooltip covers a native control.

### Bulk changes

The bar replaces the pills while tickets are selected:

```text
12 selected   Select shown   Clear        Status…  Tags…  Assignee…  Epic…  Triage…  Archive…   ✕
```

A press opens the native bulk sheet with the kind chosen and the preview already on its way. The sheet lists what will change and names every ticket that cannot, with its reason. **Apply to 11 eligible tickets** is the only filled button. The strip then says "11 tickets changed · Undo…". Limits stay: 200 tickets, one project.

### Epics and Triages

| Page | Content |
| --- | --- |
| Epics | Search, **Archived**, New Epic…. One line for each Epic: name, a thin progress line, "9 of 14 done". Two lines of its brief in the spacious layout |
| Epic | Head, brief, progress, tickets with Open and Closed. ⋯ holds Edit…, Move tickets here…, Move tickets out…, Archive… |
| Triages in the list | Closed by default, with the counts of each state. The name opens it, **›** opens its details. Purpose, then members by state |
| Past Triages | A folded line at the end of the list: "Past and empty Triages". It reads only when opened. In All Tickets it asks for a project first |
| Triage | Head, orchestrator with its state and last progress, purpose. Parts: **Tickets**, **Notes**, **Batches**, **History** |
| Batch | Phase, dates, members with their verdicts, and the outcome. Digest and revisions under Details. Read only |

### When something is missing

| Situation | Text | Action |
| --- | --- | --- |
| No ticket yet | "No tickets yet." | New ticket… on the desktop |
| No match | "No ticket matches. 3 closed tickets do." | Clear all, Show closed |
| Trash is empty | "Trash is empty." | |
| A list was refused | The reason above the list, with the time of the next try. No other list below it | Try now |
| Offline | The last list stays, with "Not up to date" | Reconnect (native banner on the Mac) |
| The open ticket is gone | "This ticket was moved to Trash" or "is no longer available" | Close |
| Archived project | "This project is archived. You can read everything." | Restore project… (native) |
| File cleaned, missing or on another computer | The reason in the place of the file | |
| An older server | The page shows what that server sends and leaves the new parts out | |

### Clicks

Presses in the Mac app are counted from its code, with the list or the ticket already open. Typing is not counted.

| Everyday task | Mac app today | Shared page |
| --- | --- | --- |
| Open another ticket while one is open | 2 | **1** |
| Show only blocked tickets | 2 | **1** |
| Change the status, no reason needed | 6 | **2** |
| Mark a Draft as Ready | 4 | **2** |
| Change the priority | 6 | **2** |
| Add a tag | 5 | **3** |
| Assign an unassigned ticket to me | 6 | **2** |
| Move to another Epic | 4 | **3** |
| Write a note | 4 | **2** |
| See the files of a ticket | 1 | 1 |
| Copy the key | 2 | **1** in the details, 2 in the list |
| Archive `n` selected tickets | `n` + 6 | `n` + **2** |
| Queue `n` selected tickets | `n` + 4 | `n` + **2** |

Archive and cleanup, removing a link, canceling, finishing an orchestration and every bulk change keep their confirmation.

### Keys

| Key | Action | Desktop | Browser |
| --- | --- | --- | --- |
| `⌥⌘↑` `⌥⌘↓` | Previous or next ticket in the visible order, also through open Triages | Navigate menu, then `move` of the page | `↑` `↓` in the list |
| `Return` | Open the focused row | Page | Page |
| `Space` | Preview the files of the focused row. In Select it marks the row | Page, native Quick Look from there | Page inspector |
| `Escape` | Closes one thing: popover, then Select, then details, then the search text | Page | Page |
| `⌘[` | Back through the opened records | Navigate menu, then `back` | The browser's own Back |
| `⌘F` | Focus the ticket search, not a find bar | Navigate menu, then `find` | `/` |
| `⌘R` | Read again without cached answers | Navigate menu, then `refresh` | Refresh button |
| `⌘N` | New ticket | Native sheet | Not offered |
| `⌘Return` | Send. From a native field it moves to the button that signs, and `Return` there sends, as CL-861 decided and Needs You does | Strip and sheets | Sends the note at once |
| `1` to `4` | Ticket, Notes, Files, Work | Page | Page |
| `F`, `V`, `S` | Filter, View, Select | Page | Page |
| `?` | List of keys | Page | Page |

Single keys work only outside text fields, and **Single-key shortcuts** in View turns them off, as in the [design system](shared-ui-design.md#keys). On Windows `Ctrl` stands for `⌘`. Every control can be reached with Tab. The list is one Tab stop, with arrow keys inside.

### Accessibility

- The list is a `grid` with one row for each ticket. The accessible name of a row holds key, title, state, priority, assignee, second line and age, in this order.
- A section heading is an `h2`, a Triage an `h3`. The details are a `region` named by the title.
- A live change speaks only when it concerns the open ticket or the focused row. "6 changes" is spoken once.
- When the focused row leaves the list, the focus goes to the nearest row and the page says so.
- The panels, sheets and the strip are native controls. VoiceOver reaches the strip as the next region after the page.
- Titles, names of statuses, tags, files and agents are plain text without direction marks, on the page and on native controls.
- 200 percent zoom, 180 percent app text and 320 px width lose no function and never scroll sideways. Wide tables and code scroll inside their own frame.
- Shapes, borders and `Highlight` carry state and selection in forced colors.

## Web, Mac and Windows

One build. The page asks for capabilities and never for a platform.

| | Browser | Mac | Windows, later |
| --- | --- | --- | --- |
| Reads | Gateway | Installed client, `/v1/owner/web` | Its own paired client |
| Changes | Plain note only | Native panels, sheets and strip | None until its own audit passes |
| Fact line | Text | Buttons | Text at first |
| Note field | Web form, page memory | Native strip, durable draft | Native, when built |
| Saved views | This browser | This Mac | This computer |
| Files | Inspector, Download | Inspector, Quick Look, Open in… | Inspector, its own preview |
| Shared or Native | Absent | One switch for Tickets, one for Epics | Absent |

**The browser gets no new right.** [The four permitted commands](web-client.md#milestone-4--basic-owner-writes-through-authelia-and-csrf) stay the only ones. On this page only `message_send` is used, for an ordinary note on a ticket. The note has no audience, mention, file, correction or Triage target in a browser. Below the note field one line says: "Everything else is changed in the Checklist desktop app." No dead button is drawn.

**Two switches.** The Mac shows **Shared | Native** on Tickets (All Tickets and projects) and on Epics, each remembered for the window under its own key. Native is the default. A ticket opened from a page follows that page. With all switches on Native the app creates no web view.

**Nothing is lost in a switch, a drop or a reload.** `WatchModel.query` and `WatchNavigation` stay the one record of filters and of what is open. The page reports a change of either with `view`, the host checks it and stores it there. While the page is shown, the model does not read lists itself. For the scroll position, open Triages and the width of the panes the page uses the [place note](web-client.md#the-place-after-a-dropped-connection) of CL-896, with a `tickets` form of its own and the same 8,000 bytes. The note never holds search text.

## The Mac host

### One more surface, no second host

CL-863 turns `DesktopHost` into a host for several pages and several projects. What belongs to one page stands behind one interface, the [surface](shared-needs-you.md#several-pages-several-projects). Tickets are the third surface. This design adds no host, no protocol and no way around it.

| A surface says | Tickets and Epics |
| --- | --- |
| Projects | All that the window shows, at most 2,048, as Needs You. A change of the project does not build the page again |
| Start | All Tickets, a project or its Epics, with the filters of the window, and the open record |
| Reads | The [reads of this page](#read-contract) and their query names |
| Field names of replies | The records of this page. An unknown name refuses the reply |
| Files | Attachments, note files and submission files of displayed tickets |
| Operations | The table below |
| Changes that matter | Tickets, Triages, Epics, taxonomy, projects, history |

- The rules for a foreign project, a revoked one, an old view and a browser link are those of [CL-899](shared-needs-you.md#several-pages-several-projects). A window has one web view at a time, as today.
- **One condition for ticket C of CL-863:** the interface is `package`, and the host does not name its surfaces in one closed list. Then the Tickets surface can live in a module of its own. `ChecklistSharedWeb` has no room for it: after C it has about 4,800 of 5,000 lines.
- `open_ticket` of Needs You opens the shared ticket when its switch is on Shared. Until now it opens the native one.
- An owner request opens through `openInbox` with project, kind and ID, as CL-899 repairs it. Today such a link fails.
- The app may ask the page for `refresh`, `move`, `select` and `find`, as on Needs You, and for `back`, `close` and `preview`. None of them changes anything.

### What the page may ask

Every request carries the view, its number, the `project_id` and only the fields of its line. The host resolves all of them against replies that it delivered to this view. Unknown kinds and fields are refused. No kind signs, sends or retries, so a hostile page has nothing to call.

| Kind | Fields | What the host does | Commands that the native control can sign |
| --- | --- | --- | --- |
| `ticket_selection` | `task_id` or `triage_id`, `revision` | Reads the record itself and draws the strip | `message_send`, and Undo of the last change |
| `deselect` | | Clears the strip | |
| `ticket_change` | `task_id`, `revision`, `what` (status, priority, tags, assignee, epic), `anchor` | Quick panel | `task_transition`, `task_edit`, `group_membership` |
| `ticket_form` | `task_id`, `revision`, `form` (title, brief, acceptance, links, archive) | The present sheet, at that field | `task_edit`, `task_link`, `attachment_cleanup_preview`, `task_archive` |
| `new_ticket` | `epic_id` or empty | New Ticket sheet | `task_create`, `epic_create`, `attachment_add` |
| `note`, `note_correct` | `message_id` for the second | Focus in the note field, or the correction sheet | `message_send` |
| `files_add` | `task_id` | Finder panel, paste, drop, queue | `attachment_add` |
| `file_manage` | `task_id`, the view's number of the file | Description, unlink, restore link, keep original, release hold | `attachment_update` |
| `look`, `compare` | As on Needs You | Native viewer and Quick Look. Here it gives no credit | |
| `file_open` | `task_id`, the view's number of the file, `how` (open_in, reveal) | macOS | |
| `copy_key`, `copy_source` | `task_id`, or `message_id` | Puts **its own** copy of the text on the pasteboard | |
| `open_link` | `task_id` or `message_id`, `address` | Opens the address when it stands in that text | |
| `group_form` | `group` (epic, triage), `group_id` or empty, `revision`, `form` (new, edit, archive, members, move_in, move_out, status, orchestrate, finish) | The present group sheets. `orchestrate` only copies an instruction | `epic_create`, `epic_edit`, `triage_create`, `triage_edit`, `group_membership`, `triage_transition`, `triage_orchestrate` with `finish` |
| `bulk_form` | `task_ids` (1 to 200) and `change`, or `change` alone for undo and recover | The present bulk sheet with that change chosen | `task_bulk_edit`, `task_bulk_undo` |
| `work_form` | `task_id`, `revision`, `form` (start, checkpoint, submit, decision, release, acknowledge, recover_claim, check_stopped, complete) | The present work sheets | The commands of `WorkReviewCommand` |
| `review_form` | `task_id`, `form` (prepare, retry, inspect, waive, release), the ID of the request or finding | The present review sheets | `review_request`, `finding_waive`, `work_release` |
| `handoff_form` | `task_id`, `form` (codex, manual, access) | The present provider sheets | `task_handoff_prepare`, `connection_allow`, `connection_revoke` |
| `open_request`, `open_project`, `native_sheet`, `native_page` | The ID, or the name of the sheet (project_settings, requirements) | Native navigation | |
| `view` | `query`, `open` | Stores filters and the open record of the window | |
| `saved_view` | `form` (list, apply, save, update, remove, defaults), `id` or `name` | The app's saved views, with a confirmation to remove | |
| `place` | At most 8,000 bytes | As today | |

One field has at most 8,192 bytes, as today. `task_ids` gets its own limit of 131,072 bytes, so that 200 IDs of 512 bytes fit.

### How a change is kept safe

| Rule of CL-857 | For tickets |
| --- | --- |
| Intent only | The page sends no new value, text, command name or command ID. The new status, tag or worker is chosen in native controls |
| Displayed facts | The host keeps a list of the tickets, groups, notes, files and findings that it delivered to this view, with their revisions (`DisplayedTickets`). A request for anything else, or for an older revision, is refused, and the page reads again. For `bulk_form` the host takes revisions from this list, never from the page |
| Native drawing | A quick panel is a native view in the same window, above the web view. Its first line is key and title of the ticket. `anchor` is only a wish. The host keeps the panel whole inside the page area and never over another native control |
| Settle, release, one press | Panels, the strip and the signing buttons of all sheets that a page can open take a press only after 400 ms of rest, after every key and button was released, and never as part of a double click. This is the same `StripGuard` as on the other pages, from `ChecklistTrustedControls` |
| Check again before signing | The present checks stay: the ticket is read again, its revision must be the one shown, and the chosen status, tag, worker, policy or Epic must still be allowed |
| One journal | One pending command for each form and target, shared by all windows and by the native page. A lost answer shows **Check receipt** and resends the same command. No new ID is made on a reload |
| Browser authority | The independent test with four literal names must stay green |
| Same arguments | Shared and Native open the same form with the same draft, so they sign the same arguments. `ticket-cases.json` holds one case for each kind of change, as `request-cases.json` does for answers |

**The note field is native.** The strip shows who will get the note before you send it, and the signature is bound to exactly these receivers. When they change, nothing is sent and the strip shows the new ones. A changed audience, a mention, an owner direction, a correction and a retraction keep their confirmation.

**Files dropped on the page** go to a native drop target above the web view. On a ticket they open Add files, on the list New Ticket. The page gets no path, name or byte of a dropped file.

**Residual risk.** A local process with the macOS Accessibility permission can press native controls, as CL-857 records.

### The strip

| State | Content |
| --- | --- |
| A ticket or Triage is open | Its key and title, which take the automatic focus and do nothing · note field, one line, up to six while typing · "To Painter and the orchestrator ▾" · Files · **Send** |
| After a change | "Moved to Blocked · Undo" for eight seconds, longer under the pointer or with focus |
| No answer yet | "It is not certain that this change arrived." · Check receipt |
| Refused | The reason in one sentence, and **Show again** opens the form with the draft |
| Nothing is open | Hidden, unless a receipt or an uncertain change is left |

Undo exists where it exists today: a status change from Queued or Canceled, an archive and a bulk change.

## Read contract

The browser reads through the gateway, the desktop host the same path behind `/v1/owner/web`. Both return the same JSON. **No new capability, no change of a grant and no write.**

### What is there and what is missing

| Data | Today | Needed |
| --- | --- | --- |
| Lists with all states, any, all and none of several tags, both assignees, Epic, Triage, sort, group | The server and `View` in the wire crate have all of it. The page sends one tag and a free text as assignee | Page only |
| Trash | `View` accepts `trash`. The browser parser and `summary_many` refuse it | Allow it for reading |
| Reason, blockers, requests, files, age in a row | In the native row, not in the browser's | New optional fields |
| Workers for the assignee filter | `/v1/agents?project_id=` | Page only |
| Saved views | On the Mac in its preferences, at most 10 for each project. The server has none | None. See [saved views](#saved-views) |
| Project default view | In the project record | `default_view` |
| Past and empty Triages | The list holds them without a filter | `state`, `text` |
| Orchestration state, member intervals | Label only | Fields and one read |
| Batches | Native only | Two reads |
| Triage notes | `history` takes only a ticket | `triage_id` |
| Epic progress and search, whole brief | Count of tickets, short summary | `completed_count`, `text`, `archived`, `epic_id` |
| Requests of a ticket | Only through all of Needs You | One read |
| Whole note with rich blocks, corrections | The first 2,048 characters | One read |
| Delivery receipts | One word | One read |
| Health, quiet work, attached conversations | Native only | One read |
| Submissions with checks, measures, playtest bundle and source runs | Manifest ID and digest | Two reads |
| Test results | A file | Page only, parsed from the file |
| Archived projects | Hidden from the browser by the grant query | See [archived projects](#archived-projects) |

### Changed reads

| Path after `/v1` | New query names | New fields, all optional |
| --- | --- | --- |
| `/tickets`, `/projects/{p}/tickets` | `filter.view.surface` also `trash` | In the row: `trashed`, `status_reason`, `blocked_by`, `blocked_count`, `request_count`, `file_count`, `entered_at`, `created_at`, `planned_kind`, `health` |
| `/projects` | `state=archived` | None |
| `/projects/{p}` | `more=1` | Only with `more=1`: `default_view {group_by, order_by}` |
| `/projects/{p}/triages` | `state=current\|past\|all`, `text` | `orchestration {state, connection, progress, started_at}`, `created_at` |
| `/projects/{p}/epics` | `epic_id`, `text`, `archived=true\|false` | `completed_count`, and `brief` with `epic_id` |
| `/projects/{p}/history` | `triage_id` in place of `task_id`, `kind=event\|message` | `rich`, `revision_state`, `is_own`, `related` |
| `/projects/{p}/tickets/{t}` | | `status_reason`, `acceptance_revision`, `canonical`, `blockers`, `closed_at`, `earlier_keys`, `pending_rules`, `release_hold`, `requirements` |
| `…/relations` | | `other` (ticket reference), `satisfied`, `reason` |
| `…/attempts` | | `provider`, `is_owner`, `is_current`, `waiting`, `quiet_since` |
| `…/review` | | On a gate: `reviewer`, `rationale`, `report`, `decided_at`, `submission_id`, `is_current`. On a finding: `resolution`, `waived_reason` |
| `…/attachments` | `more=1` | Only with `more=1`: `size`, `description`, `kept`, `cleaned_at`, `is_reference`, `added_at` |

**Why two reads ask with `more=1`.** The Mac's Media review page reads these two replies, and it [refuses a field name that it does not know](shared-needs-you.md#what-the-source-shows). `default_view` and five of the attachment fields are not in its list. Without the question the old page would fall back to Native with "Access to this project changed." Without `more=1` both replies stay byte for byte as they are.

`request_count` and `blocked_by` follow the rights: without `needs_you_read` the first is `null`. A blocker in the Trash is not named.

### New reads

| Kind | Path after `/v1/projects/{p}` | Query names | Rights beside `projects_read` | Reply |
| --- | --- | --- | --- | --- |
| `TriageStays` | `/triages/{g}/stays` | `state=current\|past`, `limit`, `cursor` | `tickets_read` | `Page<TriageStay>` |
| `TriageBatches` | `/triages/{g}/batches` | `limit`, `cursor` | `ticket_detail_read` | `Page<Batch>` |
| `BatchDetail` | `/batches/{b}` | `members`, a cursor | `ticket_detail_read` | `Detail<BatchDetail>` |
| `TicketRequests` | `/tickets/{t}/requests` | `limit`, `cursor` | `ticket_detail_read`, `needs_you_read` | `Page<RequestSummary>` |
| `TicketHealth` | `/tickets/{t}/health` | | `ticket_detail_read` | `Detail<TicketHealth>` |
| `Submissions` | `/tickets/{t}/submissions` | `limit`, `cursor` | `ticket_detail_read` | `Page<Submission>` |
| `SubmissionDetail` | `/tickets/{t}/submissions/{m}` | | `ticket_detail_read` | `Detail<SubmissionDetail>` |
| `Note` | `/messages/{m}` | | `ticket_detail_read` | `Detail<NoteDetail>` |
| `NoteDeliveries` | `/messages/{m}/deliveries` | `limit`, `cursor` | `ticket_detail_read` | `Page<Delivery>` |

```rust
record!(TicketRef { id: String, project_id: String, key: String, title: String, status_name: String, status_category: String });
record!(Reason { text: String, actor: Option<String>, at: Option<String> });

record!(TriageStay { id: String, project_id: String, triage_id: String, ticket: Option<TicketRef>, joined_at: String,
    join_reason: Option<String>, exited_at: Option<String>, exit_reason: Option<String>, actor: Option<String> });
record!(Batch { id: String, project_id: String, triage_id: String, name: Option<String>, phase: String, state: String,
    member_count: String, created_at: String, submitted_at: Option<String>, finished_at: Option<String> });
record!(BatchDetail { summary: Batch, reason: Option<String>, members: Vec<BatchMember>, more_members: Option<String> /* cursor */,
    dispatch: Option<Reason>, disposition: Option<Reason>, facts: Vec<Fact> });
record!(BatchMember { ticket: Option<TicketRef>, state: String, verdict: Option<String>, reason: Option<String> });

record!(TicketHealth { task_id: String, project_id: String, warnings: Vec<Reason>, wait: Option<Reason>, wait_overdue: bool,
    check_open: bool, last_progress_at: Option<String>, quiet: Option<Reason>, conversations: Vec<Conversation> });
record!(Conversation { label: String, provider: String, role: Option<String>, lifecycle: String, observation: String });

record!(Submission { id: String, project_id: String, task_id: String, is_current: bool, kind: String /* files, decision */,
    author: Option<String>, created_at: String, file_count: String, check_count: String, has_playtest: bool });
record!(SubmissionDetail { summary: Submission, decision: Option<Reason>, files: Vec<FilePointer>, checks: Vec<Check>,
    measures: Vec<Measure>, playtest: Option<Playtest>, sources: Vec<SourceRun>, facts: Vec<Fact> });
record!(FilePointer { attachment_id: Option<String>, name: String, version: Option<String>, sha256: Option<String>,
    availability: String, role: Option<String> /* build, state, screenshot, log */ });
record!(Check { name: String, result: String, detail: Option<String> });
record!(Measure { name: String, unit: Option<String>, before: Option<String>, after: Option<String>, limit: Option<String> });
record!(Playtest { scenario: Option<String>, build: Option<String>, version: Option<String>, platform: Option<String>, files: Vec<FilePointer> });
record!(SourceRun { id: String, state: String, kind: String, result: Option<String>, started_at: Option<String>, finished_at: Option<String>, facts: Vec<Fact> });
record!(Fact { name: String, value: String });

record!(NoteDetail { id: String, project_id: String, task_id: Option<String>, triage_id: Option<String>, author: String, origin: String,
    created_at: String, purpose: Option<String>, action_requested: Option<String>, reply_state: Option<String>, text: String,
    content_json: Option<String> /* exact stored text */, content_verified: bool, is_own: bool, revision_state: Option<String>,
    revisions: Vec<NoteRevision>, more_revisions: bool, related: Vec<TicketRef>, files: Vec<FilePointer>, request_id: Option<String> });
record!(NoteRevision { id: String, kind: String /* correction, retraction */, text: String, content_json: Option<String>, author: String, created_at: String });
record!(Delivery { id: String, message_id: String, recipient: String, role: Option<String>, state: String, created_at: String,
    queued_at: Option<String>, acknowledged_at: Option<String>, addressed_at: Option<String>, waived_at: Option<String>, steps: Vec<Reason> });
```

- `Fact` carries what stands under **Details** or **Verification info**: revisions, digests, manifest IDs. The server names each one in plain words. The page prints them as they come.
- The [conventions](shared-ui-design.md#shapes) hold: decimal strings, RFC 3339 times in UTC, `null` for a missing value, records built from closed structs.
- Pages have at most 50 rows. Lists have at most 256 KiB, except `Submissions`. Details have at most 4 MiB. A page that is too large returns fewer rows and a cursor.
- Bounds, each kept by the server and checked by the decoder: 100 revisions of a note, 32 rich blocks, 200 checks, 200 measures, 1,000 files in a submission, 50 source runs, 100 conversations, 100 warnings, 40 facts, 100 steps of a delivery. The server cuts a longer list and says so in a fact "More".
- `TicketRequests` uses the row of a request from `checklist-store-request-browser` (CL-863), not a copy of it.
- `ReadPath.item` already exists. `submissions/{m}` uses it, and it is part of `Scope::selector()`.

**What never leaves the server:** host paths, workspace paths, machine names of references, claim tokens, attempt credentials, session authorization values, direction cursors, destination tokens, membership snapshots, lease and hold IDs, object keys, proofs, signatures. `TicketHealth` names a conversation by its label, not by its session ID. The native forms read what they sign through their own native routes.

### Compatibility

| Case | Result |
| --- | --- |
| New page, older server | New fields are absent and new paths answer 404. The page leaves those parts out. The desktop offers Native |
| Older browser page, new server | The decoder drops what it does not know |
| Mac app of an earlier release, new server | It reads only replies that did not change. A test compares the two replies above and the media replies byte for byte |

### Where each route is checked

A route works only when every one of these places knows it. T0 changes all of them at once.

| Place | What it holds |
| --- | --- |
| `ReadPath`, `ReadQuery` and `ReadKind` in `checklist-wire/src/protocol/` | Path, query names, page limits and byte limits. Gateway and server use the same code, so the gateway needs no list of its own |
| `RICH_READ_PATHS` and `capability()` in `checklist-api-identity/src/browser/routes.rs` | The right for each kind, and the same path behind `/v1/owner/web` |
| `event_families()` in the page fence | What makes an answer old |
| `testing/edge.js` and the Fleet template | The [edge rules](#edge-rules) |
| `routes.js` and `ticket-routes.js` | Address, change class and right on the page |
| `NativeProjection` and the reads of the Tickets surface | The shapes that the Mac host forwards, for the projects of the window |
| The field names of the Tickets surface | Every name that may reach the page. An unknown one refuses the reply |
| The cursor names of the host | `next_cursor` and `more_members` are masked for one view, as `more_tickets` is today |

The Mac host refuses a path for a project outside its scope, an unlisted query name and a cursor of another list before anything leaves the app. File bytes keep their two routes. A host answers them only for files that it listed in this view, with the exact version and digest.

### Statements, fences and events

- Every read has a fixed number of statements, whatever its rows contain: one for the fence, one for the page and at most two more for the parts of a detail. A test counts them for one row and for 50.
- The new row fields join `SUMMARY_PROJECTION` in one set. `blocked_by` names the first open required prerequisite by key. No query runs for each row.
- Epic progress counts done tickets in the same statement as the total.
- Fence families:

| Kind | Families |
| --- | --- |
| `TriageStays`, `TriageBatches`, `BatchDetail` | `triage`, `group`, `task`, `ticket`, `batch`, `status`, `import_receipt`. Batches also `review`, `finding` |
| `TicketRequests` | `request`, `human_request`, `task`, `ticket`, `import_receipt` |
| `TicketHealth` | `task`, `ticket`, `attempt`, `session` |
| `Submissions`, `SubmissionDetail` | `task`, `ticket`, `manifest`, `attachment`, `review`, `batch`, `import_receipt` |
| `Note`, `NoteDeliveries` | `message`, `delivery`, `conversation`, `session`, `task`, `ticket` |

- **Live changes need two additions** in `activity/browser.rs`: `batch` counts as `triages`, and a message of a Triage counts as `history`. Today both arrive as nothing, so an open Triage would stay old. No new class is needed.
- On the Mac the surface says which changes matter and which classes they become. A shared test holds this table equal to the classes that the server sends for each family.
- **No migration is expected.** If the plan gate asks for an index, it becomes its own ticket. Every statement goes through `sql_plans`, and the allow list does not grow.

### Saved views

A view is the owner's own list setting: name, filters, sort, grouping, rows. It is no project data, so it stays where the owner made it.

- **Mac:** `TicketViewPresets` stays the store, with its limits of 10 views and 80 characters. The page lists and applies them through `saved_view`. Existing views appear without a move.
- **Browser:** the same record in `localStorage`, bound to the project. It holds IDs, choices and the name, never search text. Saving a view with a search says "The search text is not saved in this browser."
- **Project default:** `default_view` of the project. **Use project defaults** applies it. It is edited in Project Settings, as today.

### Archived projects

The Mac's reader already includes archived projects. The browser's grant query excludes them (`NOT p.archived` in `checklist-store-identity-access/src/browser/scope.rs`), although [pairing grants them](web-client.md#reader-scope-follows-the-owner). The change is narrow:

- A second list, `/v1/projects?state=archived`, and reads of one archived project by its selector.
- Events, note sending and every other command stay refused for an archived project. The event scope and the owner write fence keep `NOT archived`.
- Archived projects do not count against the 2,048 active ones, and never take a place from one.
- An independent reviewer checks this part by itself, because it touches the reader's scope. If it does not pass, archived projects stay on the desktop, and the browser says so.

### Edge rules

The edge answers an unknown name with its own 404, and no log shows it. Change `apps/web/testing/edge.js` and Fleet's `stacks/checklist/web-active.caddy.tmpl` together, and **release the edge first**. `SEG` and `Q(…)` have the [meaning of CL-891](shared-ui-design.md#edge-rules).

| Path after `^/v1` | Names in `Q` |
| --- | --- |
| `/projects` | `state=archived`, `cursor` |
| `/projects/P`, `/projects/P/tickets/SEG/attachments` | Add `more=1` |
| `/projects/P/triages` | Add `state=(current\|past\|all)`, `text=[^&]*` |
| `/projects/P/epics` | Add `epic_id=[^&]*`, `text=[^&]*`, `archived=(true\|false)` |
| `/projects/P/history` | Add `triage_id=[^&]*`, `kind=(event\|message)` |
| `/projects/P/triages/SEG/stays` | `state=(current\|past)`, `limit`, `cursor` |
| `/projects/P/triages/SEG/batches` | `limit`, `cursor` |
| `/projects/P/batches/SEG` | `members=[A-Za-z0-9_-]+` |
| `/projects/P/tickets/SEG/(requests\|submissions)` | `limit`, `cursor` |
| `/projects/P/tickets/SEG/health`, `/projects/P/tickets/SEG/submissions/SEG`, `/projects/P/messages/SEG` | None |
| `/projects/P/messages/SEG/deliveries` | `limit`, `cursor` |

The test copy also refuses `/v1/projects?cursor=…`, which the web client needs once a reader has more than one page of projects. The rule above fixes that. Whether the live template has the same gap must be checked in Fleet.

### Decoders and rules in `checklist-web-core`

One exported decoder for each new read, with the rules of [CL-891](shared-ui-design.md#checks-in-checklist-web-core): the reply must name the project and parent that were asked, IDs are unique, lists keep their bounds. An optional field that an older server leaves out is no error.

Three pure rules move into Rust, so that no page has its own:

| Export | Input | Output | Limits, as in the Mac app |
| --- | --- | --- | --- |
| `ticketNextStep` | Ticket detail | Kind and values of the sentence | |
| `richText` | Markdown, or the stored blocks of a note | A closed tree: heading, paragraph, quote, list, code, table, chart, file, link, text with bold, italic, strike, code | 32 blocks, 200 rows by 20 columns, 20 series and 1,000 points, 65,536 bytes of HTML and 2,000 elements |
| `testResults` | Bytes of a file | Format, counts, failing names, warnings | 4 MiB, 20,000 cases, NUnit XML, TRX, Swift XCTest |

- The page builds nodes from the tree with `createElement` and `textContent`. Markup never reaches the page as markup.
- **The browser keeps its rule** that ticket text is never read as HTML, CSS or a link target ([web client](web-client.md#milestone-2--scoped-read-projections-and-web-workspace)). There an HTML block shows its plain fallback, and an address is text with **Copy**.
- The Mac app draws both today, so its shared page does too, by capability. An HTML block becomes a tree with the closed set of elements and styles of `DetailHTMLDocument.swift` and `DetailHTMLStyles.swift`. Anything outside it shows the fallback. A link must be `https` without user and password. The host opens it only when the exact address stands in a text that it delivered to this view.
- Charts are SVG with the numbers one press away as a table. Four inks (`--accent`, `--change`, `--look`, `--ink-2`) with five line patterns keep 20 series apart. Labels stand at the lines, not only in a legend.
- `quick-xml` is already in the lock file. Entities and document types are refused before parsing.
- A text or result file is fetched whole and checked against its listed size and SHA-256, as clips are. Text is shown up to 128 KiB. The gateway sends such files as `application/octet-stream`, so the page decides by name and content, never by type.
- The Swift cases become shared files, `rich-text.json` and `test-results.json` in `apps/macos/Tests/Shared/`. Swift and Rust must both pass them until CL-866 removes the Swift side.

## Every function has a place

All 93 rows of the [function map](shared-mac-web-functions.md) in the scope of CL-900. **None is removed.** T0 to T7 are the [tickets](#the-tickets).

"Desktop" uses these letters: **Q** quick panel, **S** native sheet, **N** native strip, **H** native service without a signature, **W** native window part that stays as it is. A dash in "Browser" means that the page there shows the facts and has no control.

### Workspace, navigation and capture

| Row | Function | Shared page | Desktop | Browser | Ticket |
| --- | --- | --- | --- | --- | --- |
| 15 | Project sidebar and selection | Rail of the browser page | W | Rail, with a folded group for archived projects | T2 |
| 16 | Project switcher with All Projects, New and Settings | Search above the rail from 12 projects on | W | Search. New and Settings: — | T2 |
| 17 | Sidebar show, hide, width by drag and keys | Hide button and a `separator` at the rail | W | The same | T2 |
| 18 | Tickets and Epics tabs | Tabs | W | Tabs | T0 |
| 23 | Next and previous ticket ⌥⌘↑/↓ | `move` in the visible order, opens the ticket | W menu | ↑ ↓ | T2 |
| 24 | Back ⌘[, close, Escape | Back through 16 records, Escape closes one thing | W menu | Browser's Back, Escape | T3 |
| 25 | Overview ⌘1, Needs You ⌘2 | Not on this page | W menu | Needs You in the rail. Overview comes with CL-865 | T0 |
| 26 | Refresh ⌘R | `refresh`, without cached answers | W menu | Refresh button | T0 |
| 27 | Find ⌘F in keys, title, brief, notes | Search field, searches while typing | W menu | `/` | T2 |
| 28 | Connecting, stale and retry | "Not up to date" in the list and details | W banner | Status line | T0 |
| 29 | Last change, recovery and queue banner | Strip for the open ticket | W banner, N | The page's own unconfirmed note | T0 |
| 31 | New Ticket ⌘N | New ticket…, with project and Epic of the present view | S | — | T5 |
| 32 | Kinds, defaults, Bug and Playtest fields | The same sheet | S | — | T5 |
| 33 | New Epic inside New Ticket | The same sheet | S | — | T5 |
| 34 | Files from Finder | The same sheet | S | — | T5 |
| 35 | Paste, drop, copy or reference, remove from the queue | The same sheet. A drop on the list opens it | S | — | T5 |
| 36 | Draft, changed target, retry without a second ticket | The same sheet and its journal | S | — | T5 |
| 45 | Clear search | ✕ in the field, Escape | Page | Page | T2 |

### Tickets

| Row | Function | Shared page | Desktop | Browser | Ticket |
| --- | --- | --- | --- | --- | --- |
| 52 | All Tickets and project lists, status groups, paging, retry | The list | Page | Page | T2 |
| 53 | Done, Archived, Canceled | Closed, then the pills | Page | Page | T2 |
| 54 | Trash browsing | Trash | Page | Page | T1, T2 |
| 55 | State groups, Parked as one, custom statuses | Pills, Filter · Status | Page | Page | T2 |
| 56 | Tags any, all, none, several | Filter · Tags | Page | Page | T2 |
| 57 | Planned and current assignee, paged workers | Filter, workers 50 at a time with a search | Page | Page | T2 |
| 58 | Epic and Triage filters | Filter, with "No Epic" and "No Triage" | Page | Page | T2 |
| 59 | Manual, priority, recent. Status, Epic, flat | View | Page | Page | T2 |
| 60 | Personal views and project default | View | Kept by the app | This browser | T2 |
| 61 | Focus by press and key, Space preview, stable refresh | Row, inspector, held list | Page, H for Quick Look | Page | T2, T4 |
| 62 | Row menu Open and Copy Key | Row menu by secondary press, ⇧F10 and **⋯** on the row | H | Open, Copy key by the browser's clipboard | T2 |
| 63 | Select, ranges, shown, clear, eligible count | Select, bulk bar | Page | — | T2 |
| 64 | Bulk status, Ready, cancel, reopen | Bulk bar · Status… | S | — | T6 |
| 65 | Bulk tags, assignee, Epic, Triage, archive | Bulk bar | S | — | T6 |
| 66 | Skip refused, apply eligible, receipt, Undo | Bulk sheet, strip | S, N | — | T6 |

Selecting has no purpose in a browser, because nothing can be done with a selection there.

### Details

| Row | Function | Shared page | Desktop | Browser | Ticket |
| --- | --- | --- | --- | --- | --- |
| 79 | Ticket detail with close, back, key, title, brief, status, dates, priority | Details pane | Page | Page | T3 |
| 80 | Rich Markdown, raw and styled, code | `richText`, **Source** under each text | Page | Page | T3 |
| 81 | Edit title, brief, outcome, acceptance, priority, tags with a kept draft | Edit… | S, Q for priority and tags | — | T5 |
| 82 | Status, reason and possible next action | Fact line and next step | Page | Sentence without a button | T3 |
| 83 | Status picker, Ready, back to queue, priority, tags | Press on the fact | Q | — | T5 |
| 84 | Cancel and reopen with reason | Status panel, with a reason field | Q | — | T5 |
| 85 | Planned assignee, eligible workers, reason, old drafts | Press on the assignee | Q, S for a kept draft | — | T5 |
| 86 | Archive and unarchive | ⋯ · Archive… | S | — | T5 |
| 87 | Cleanup impact before archiving | The same sheet | S | — | T5 |
| **88** | Trash move, restore, single Undo | **Limitation kept.** Trash is for reading. Move and restore had no control in 10A already, and none is added. Undo of a status change and of an archive is in the strip | N | — | T5 |
| **89** | Purge preview | **Limitation kept.** The contract stays dormant and has no control. A removed ticket says "This ticket was permanently removed." | None | None | T3 |
| 90 | Related tickets, canonical duplicate, prerequisites | Links, next step | Page | Page | T3 |
| 91 | Add and remove links, required or order only, search | ⋯ · Links… | S | — | T5 |
| 92 | Ticket note, audience, mentions | Strip | N | Plain note | T4 |
| 93 | Files in a note | Strip · Files | N | — | T4 |
| 94 | Correct and retract an own note | Note · Correct… | S | Shows both texts | T4 |
| 95 | Events and history, separate notes, family history, paging | Notes, with Notes, Events and All. [Families](#the-families-of-the-old-history) in their own parts | Page | Page | T4 |
| 96 | Delivery, queued, picked up, acknowledged | One word on the note, press for the receipts | Page | Page | T4 |
| 97 | Add and update files, managed copy, Open in… | Files · Add…, file · Manage… | S, H | Download | T4 |
| 98 | File facts, missing and cleaned states | Inspector, reason in place | Page | Page | T3 |
| 99 | Markdown and text files, raw and styled | Inspector with Styled and Raw | Page | Page | T3 |
| 100 | Still thumbnails, Quick Look | Thumbnails in Files, Quick Look | H | Inspector | T4 |
| 101 | Open owner requests, saved answers | Ticket part · Requests, each opens Needs You at that request, shared or native | H | Opens Needs You | T3 |
| 102 | Triages in the list with counts and groups | The list | Page | Page | T2 |
| 103 | Past, archived and empty Triages | Folded line at the end | Page | Page | T2 |
| 104 | Triage brief, orchestrator, member intervals, actors | Triage details, History | Page | Page | T6 |
| 105 | Frozen batches with phase and lineage | Batches | Page | Page | T6 |
| 106 | Triage notes, delivery, send ⌘Return | Triage · Notes, strip | N | Reading only | T4, T6 |
| 107 | Create and edit a Triage plan | New Triage…, ⋯ · Edit… | S | — | T6 |
| 108 | Archive and restore, affected members | ⋯ · Archive… | S | — | T6 |
| 109 | Members, one status for all together | ⋯ · Members…, Status for all… | S | — | T6 |
| 110 | Orchestration state and next step | Line below the name, ⋯ · Orchestration… | S copies the instruction | State | T6 |
| 111 | Epic list and detail, brief, archived, tickets | Epics tab, Epic details | Page | Page | T6 |
| 112 | Epic progress, whole catalog | Progress line, search | Page | Page | T6 |
| 113 | Create an Epic | New Epic… | S | — | T6 |
| 114 | Edit an Epic with a kept draft | ⋯ · Edit… | S | — | T6 |
| 115 | Tickets of an Epic | Epic details, Open and Closed | Page | Page | T6 |
| 116 | Add, move, remove with confirmation | ⋯ · Move tickets here…, out… | S | — | T6 |
| 117 | Press outside closes, input is safe | Empty part of the list, the visible strip in Compact | Page | Page | T3 |
| 118 | Primary Epic of a ticket, paged, confirmed | Press on the Epic | Q with confirmation | — | T5 |
| 119 | Archived project, restore | Banner above the list | S for Restore | Banner | T1, T2 |
| 120 | Exact rich source, tables, charts, embedded files | `richText`, Source with Copy, file opens the inspector | Page, H | Page. HTML blocks and links as text | T3 |

#### The families of the old history

The frozen app had one list "Work, review & file history" with eleven families. Each has a place now, with all its pages:

| Family | Place |
| --- | --- |
| Files | Files, with cleaned and unlinked ones under "Earlier files" |
| Work attempts, Ticket connections | Work · Attempts, Conversations |
| Targets, Source executions | Work · Submissions and their Sources |
| Gate requests, Verdicts, Findings, Finding responses | Work · Reviews |
| Human requests | Ticket · Requests, with answered ones |
| Aliases | Details · Earlier keys, from the new optional field `earlier_keys`. The server keeps them as `task_alias` records |

### Work, conversations and review

| Row | Function | Shared page | Desktop | Browser | Ticket |
| --- | --- | --- | --- | --- | --- |
| 139 | Attempts, present and earlier, checkpoints | Work · Attempts | Page | Page | T7 |
| 140 | Health, warnings, stopped handler | Work · top line, next step | S for the check | Warnings | T7 |
| 141 | Owner claims, releases, checkpoints | Work, next step | S, claim vault | — | T7 |
| 142 | Acknowledge changed rules | Work | S | — | T7 |
| 143 | Submit files or a recorded decision | Next step, Work | S | — | T7 |
| 144 | Provider readiness, real target, existing conversations | Work · Conversations | S, native Settings | Labels and state | T7 |
| 145 | Prepare a continuation, copy, open the app | Conversations · Continue… | S, H | — | T7 |
| 146 | Allow and revoke a conversation | Conversations · Access… | S | — | T7 |
| **147** | Review requirements of a ticket | **Limitation kept.** A read-only summary and "Set for the project and this kind of ticket." The button opens Project Settings · Work. A ticket of its own cannot be changed | H | Summary | T7 |
| 148 | Present and earlier submissions, exact evidence | Work · Submissions with a chooser | Page, S to inspect | Page | T7 |
| 149 | Outcomes, findings, reasons, report | Work · Reviews | Page | Page | T7 |
| 150 | Waive a finding with a reason | Finding · Waive… | S | — | T7 |
| 151 | Start or retry an independent review, copy the instruction | Reviews · Prepare… | S, H | — | T7 |
| 152 | Release an earlier owner review claim | Reviews · Release… | S | — | T7 |
| **153** | Record an independent verdict | **Limitation kept.** The history of verdicts is shown. The owner's own verification opens Needs You. An independent verdict stays with the eligible reviewer | H | History | T7 |
| 154 | Complete after the gates | Next step · Check and complete… | S | — | T7 |
| 155 | Measures, test results, playtest bundle | Submission, `testResults` | Page | Page | T3, T7 |
| 156 | Source result, reveal in Finder | Submission · Sources, file · Reveal | H | Facts | T7 |

### Changes since the 10A report

CL-864 asks for every line of the map, so the later rows that touch these pages are here too.

| Source in the map | Function | Place | Ticket |
| --- | --- | --- | --- |
| 753fae2a | Snapshot and cursor together, only affected parts read again, input kept across windows | Live updates of the page, host table of classes | T0, T2 |
| 05bc802b | Old Epic results go when the search changes | Epics, one generation for each search | T6 |
| b5b3fcb8, afdaf29a | State groups inside each Triage, next page while scrolling, navigation restored | The list, place note | T2 |
| f685e900, b594e8c0 | Triage bulk change bound to the preview, changed selection after recovery | Bulk sheet, unchanged | T6 |
| 27708347, befbdf9b | 2,048 projects, retry of a failed start | Present page | T0 |
| f3f997e3, 8b458421, 67ead272 | Bounded memory, validators, 1,500 tickets with small updates | Present page, new row heights | T2 |
| 3994d49c, 25458aa0 | Filter choices refreshed, late answers dropped, detail read in order | Present page | T2, T3 |
| 4099202f | Purpose, provenance, requested action, reply state | Note card | T4 |
| 92519d22 | Wait and progress of the active attempt | Second line, next step | T2, T3 |
| 405b2893, a19652a3 | Pages of one place only, retry with the planned time | Present page | T2 |
| 42978e78, 09febfbf | Long lists in parts, place kept, Load more honored | Present page | T2 |
| 908a96b9 | A Quick Look preview ends once and releases its file | Native preview, unchanged | T4 |
| 5b9f56c7 | Gemini in assignment and review preparation | Assignee panel, review sheet | T5, T7 |
| 433a2d86 | Continuation and review prompts for an eligible conversation | Conversations, Reviews, Orchestration | T6, T7 |
| b207e928, de3c097f | File facts, exact download, plain note, exact retry | Inspector, note form | T3, T4 |

**Room for later work.** CL-756 and CL-757 plan a card for external items, a source badge and a source filter. The card gets its place in the Ticket part below Links, the badge in the row fields of View, the filter in Filter. This page adds none of them.

## Native modules

**`ChecklistTransport` and `ChecklistOwner` get no change from CL-864.** Both have 5,000 of 5,000 lines today, and `ChecklistMedia` has 4,997. Ticket D of CL-863 moves files out of `ChecklistOwner`. That makes room there, and this design still adds nothing to it. The trusted controls and the general host also come from CL-863, see its [module table](shared-needs-you.md#modules-on-the-mac).

| Module | Path in `apps/macos/Sources` | Content | May import | Lines, planned |
| --- | --- | --- | --- | --- |
| `ChecklistTrustedControls`, from CL-863 D | `ChecklistTrustedControls/` | `StripInput`, `StripVisibility`, `DecisionButton`, `StripInk`. T0 adds `CommitButton` | AppKit, SwiftUI | 60 more |
| `ChecklistSharedWeb`, from CL-863 C | `ChecklistSharedWeb/` | The host and its surface interface | Unchanged | None. It is nearly full |
| `ChecklistTicketPanels`, new | `ChecklistTicketPanels/` | `TicketIntent`, router, strip, quick panels, note field, files, New Ticket | Transport, Owner, Style, WatchCore, TicketActions, DetailFeatures, Capture, Groups, TrustedControls. **Not WebKit, not SharedWeb** | 3,100 |
| `ChecklistGroupPanels`, new | `ChecklistGroupPanels/` | Epics, Triages, bulk | TicketPanels, Groups, ListOptions. **Not WebKit** | 1,000 |
| `ChecklistWorkPanels`, new | `ChecklistWorkPanels/` | Work, reviews, findings, conversations | TicketPanels, WorkReview, NativeHandoff. **Not WebKit** | 1,200 |
| `ChecklistSharedTickets`, new | `ChecklistSharedTickets/` | The Tickets surface: reads, field names, `DisplayedTickets`, change classes, saved views, files | SharedWeb, TicketPanels, WatchCore, Evidence. **No module that signs a ticket change** | 1,400 |

**The compiler keeps the border.** The module with the web view turns a request of the page into a `TicketIntent` value and can do nothing more. The modules that sign cannot see WebKit. A test reads the imports of both sides and fails when one crosses. No arrow points back.

`CommitButton` is the signing button of a sheet. Opened from a shared page it is a guarded `DecisionButton`. Opened from the native page it is the present button. Each present sheet changes one line for it.

`DetailFeatures`, `Actions`, `Groups`, `ListOptions`, `WorkReview` and `Capture` have between 1,496 and 3,629 lines and keep their forms. Each gets one `package` entry that opens a form for a ticket, group or selection.

Server: the ticket parts of `checklist-store-project-access` (5,131 lines with tests) move into a new crate `checklist-store-ticket-browser`, as CL-893 did for media. The new reads go there too. The crate map in [architecture](architecture.md#workspace-and-crate-boundaries) changes with it.

## Limits to meet

| Test | Limit |
| --- | --- |
| First useful content, search result, live change | Median and p95 within native + 250 ms, ten pairs, as [CL-857](shared-mac-web.md#renderer-decision-after-the-follow-up) sets |
| Scrolling 1,500 tickets with 30 Triages open | p95 frame interval within one display refresh of native. No lost place, selection or input |
| Memory after scrolling and closing | Native + 200 MiB with all web helpers. With all switches on Native no web process |
| 100 live changes, a reconnect, a switch to Native and back | Selection, open Triages, place, typed text and unsent note are the same |
| Every kind of signed change | One test holds the answer back, repeats the press and sees one effect |
| A press on a panel to the recorded change | No slower than the native sheet on the same scripted server |
| Contrast, 320 px, 200 percent zoom, 180 percent text, forced colors, Reduce Motion | Checked in Chromium and WebKit, in light and dark |

Known for the Mac: 3.1 ms of its own time for the first page of 1,500 tickets and 0.35 ms for a small update (CL-695).

## What the first page has cost

Lines added from 25 to 26 December 2026, counted from the commits of each ticket. Generated data and documents are left out.

| Ticket | Part | Source | Tests |
| --- | --- | --- | --- |
| CL-858 | Manifest, module splits | 1,186 | 409 |
| CL-859 | Embedded Mac host | 1,734 | 1,160 |
| CL-892 | Take player | 1,476 | 893 |
| CL-893 | Seven server reads | 6,621 | 4,456 |
| CL-895 | Mac host for whole rounds | 1,008 | 817 |
| CL-860 | The page | 3,593 | 2,085 |
| CL-861 | Native decision strip | 2,153 | 1,277 |
| CL-897 | Each thing once | 112 | 156 |
| **Together** | | **17,883** | **11,253** |

The record of the pass has 17,978 source lines and CL-899 counts 17,911. The three differ by at most 95 lines, in how single files are sorted. CL-857, CL-890 and CL-891 added no product code here. CL-896 is still open and is not in the sum.

**What that means for tickets.** The native media pages have 4,997 lines. `Tickets/` and `Epics/` have 15,904, which is 3.2 times as much. The same cost for each line would give more than 40,000 new lines, without the parts that are built once. This design needs less than half of that, for three reasons:

1. 7,557 of the 15,904 lines are forms, drafts and signed commands. They stay and are opened by the page.
2. The web already has the lists, paging, small updates and five parts of the ticket detail.
3. Host, manifest, tokens, strip rules and place note exist. The host for several projects and the shared controls come with CL-863. No new player and no proof of files is needed.

The sizes below are planning figures from these numbers. They can be wrong by half or double, and each ticket records its real ones. Tests are planned near the measured share of 0.63 lines for each source line.

## The tickets

Eight tickets under CL-864. T0 comes first. It fixes every shared file and the whole contract, with recorded example replies. After it, T1 to T7 do not wait for each other.

```text
CL-862 yes ─▶ CL-863 A to D ─▶ T0 ─┬─▶ T1 server reads ────────┐
                                   ├─▶ T2 lists                │
                                   ├─▶ T3 details              │
                                   ├─▶ T4 notes and files      ├─▶ CL-864 whole check,
                                   ├─▶ T5 daily changes        │   then the owner compares
                                   ├─▶ T6 Epics, Triages, bulk │
                                   └─▶ T7 work and reviews ────┘
```

| | Title | Rows | Source | Tests |
| --- | --- | --- | --- | --- |
| T0 | Lay the shared ground for ticket pages: contract, Tickets surface, module borders and one switch each | 18, 25, 26, 28, 29 | 1,700 | 1,100 |
| T1 | Let the web and the Mac read everything about tickets, Epics and Triages | Data for 54, 80, 90, 96, 101 to 106, 111, 112, 119, 120, 139, 140, 148, 149, 155, 156 | 2,700 | 1,900 |
| T2 | Show ticket lists with filters, saved views, Trash and Triages on one shared page | 15 to 17, 23, 27, 45, 52 to 63, 102, 103, 119 | 2,600 | 1,600 |
| T3 | Read a ticket on one shared page: text, tables, charts, test results and files | 24, 79, 80, 82, 89, 90, 98, 99, 101, 117, 120, 155 | 2,900 | 1,800 |
| T4 | Write notes and open files from the shared ticket page | 61 (Quick Look), 92 to 97, 100, 106 | 2,000 | 1,300 |
| T5 | Change a ticket in two presses, and create one, from the shared page | 31 to 36, 81, 83 to 88, 91, 118 | 2,200 | 1,400 |
| T6 | Run Epics, Triages and bulk changes from shared pages | 64 to 66, 104 to 116 | 2,800 | 1,700 |
| T7 | Do the owner's own work, reviews and handoffs from the shared page | 139 to 156 | 2,500 | 1,600 |
| | **Together** | | **19,400** | **12,400** |

### Who owns which files

A ticket changes only its own files. New files are marked with +. All page files are flat in `apps/web/`, as the manifest requires, with at most 270 code lines each. The manifest lists new files by itself.

| | Web, in `apps/web/` | Mac, in `apps/macos/Sources/` | Server, in `server/crates/` |
| --- | --- | --- | --- |
| T0 | `index.html`, `style.css`, `tokens.css`, `glyphs.js`, `dom.js`, `popover.js`, `layout.js`, `navigation.js`, `routes.js`, `app.js`, `list-page.js`, `project-view.js`, `live.js`, `live-frontier.js`, `events.js`, `media-host.js`, +`ticket-routes.js`, +`ticket-intents.js`, +`detail-segments.js`, `testing/edge.js`, +`testing/ticket-server.js`, +`testing/tickets/*.json` | `../Package.swift`, `../scripts/affected_checks.py`, `ChecklistTrustedControls/`, `ChecklistSharedWeb/` only where CL-863 C left the interface closed, +`ChecklistTicketPanels/*.swift` (intent, router, strip frame), +`ChecklistSharedTickets/Page/`, `ChecklistApp/App/` | `checklist-wire/`, `checklist-api-identity/src/browser/`, `checklist-api-registry/src/registry/routes.rs`, `checklist-web-core/src/lib.rs`, `rich.rs`, `rich/`, `../Cargo.toml`, `../Cargo.lock` |
| T1 | None | None | +`checklist-store-ticket-browser/`, `checklist-store-project-access/`, `checklist-store-identity-access/src/browser/`, `checklist-store-activity-service/src/activity/browser.rs`, `checklist-difftest/tests/`+`browser_tickets/`, `../sql/` after T0. In Fleet: `stacks/checklist/web-active.caddy.tmpl` |
| T2 | `tickets-view.js`, `ticket-groups.js`, `filters-view.js`, `main-pane.js`, `loader.js`, `cache.js`, +`ticket-row.js`, +`ticket-filter.js`, +`ticket-views.js`, +`ticket-select.js`, +`past-triages.js`, +`rail.js`, +`lists.css` | +`ChecklistSharedTickets/Lists/`, `ChecklistApp/Tickets/Model/`, `ChecklistApp/Tickets/ListOptions/` without `TicketBulk*` | None |
| T3 | `detail-pane.js`, `detail-view.js`, `media-view.js`, `inspector-model.js`, +`detail-ticket.js`, +`detail-links.js`, +`rich-text.js`, +`rich-chart.js`, +`test-results.js`, +`detail.css`, +`rich.css` | +`ChecklistSharedTickets/Detail/`, `../Tests/Shared/`+`rich-text.json`, +`test-results.json` | `checklist-web-core/src/`+`rich_text/`, +`test_results/`, +`next_step/`, +`text_exports.rs` |
| T4 | `write-view.js`, `detail-actions.js`, +`detail-notes.js`, +`note-card.js`, +`note-delivery.js`, +`detail-files.js`, +`notes.css` | +`ChecklistTicketPanels/Notes/`, +`ChecklistTicketPanels/Files/`, +`ChecklistSharedTickets/Files/`, `ChecklistApp/Tickets/DetailFeatures/`, `ChecklistApp/Evidence/` | None |
| T5 | +`detail-edit.js`, +`edit.css` | +`ChecklistTicketPanels/Edits/`, `ChecklistApp/Tickets/Actions/`, `ChecklistApp/Capture/`, `ChecklistApp/Tickets/Groups/TicketPrimaryEpic*.swift` | None |
| T6 | +`epics-view.js`, +`epic-detail.js`, +`triage-detail.js`, +`batch-view.js`, +`bulk-bar.js`, +`groups.css` | +`ChecklistGroupPanels/`, `ChecklistApp/Tickets/Groups/` without `TicketPrimaryEpic*`, `ChecklistApp/Tickets/ListOptions/TicketBulk*`, `ChecklistApp/Epics/` | None |
| T7 | +`detail-work.js`, +`attempts-view.js`, +`submission-view.js`, +`review-view.js`, +`conversations-view.js`, +`work.css` | +`ChecklistWorkPanels/`, `ChecklistApp/Tickets/WorkReview/`, `ChecklistApp/NativeHandoff/`, `ChecklistApp/Agents/T3TicketActions.swift` | None |

- **T0 makes the places.** It creates every new file above with its present content or an empty part, links all style sheets and registers all modules, reads and kinds of request. A kind without its form answers "Open this in the native page". It moves the present ticket statements into the new crate without a change of their text, and adds `quick-xml` to `checklist-web-core` with the detection of the file format. So `Cargo.lock` and `Package.swift` change once, and T1 to T7 never open a shared file.
- **Tests** go into files named after the ticket's part. New Swift tests need new targets, because `ChecklistSharedWebTests` has 4,479 lines and `ChecklistWatchTests` 5,621: `ChecklistSharedTicketsTests` for T0 to T3 and `ChecklistTicketPanelsTests` for T4 to T7, one folder for each ticket.
- **Documents.** T0 adds one heading for each ticket to [ui.md](ui.md) and [web-client.md](web-client.md). Each ticket writes under its own. T1 also owns `api.md` and `architecture.md`.
- **Only the orchestrator** changes `apps/macos/Bundle/WebApp.sha256`, once for each combined round, and `quality/`.
- A ticket that needs a change in a foreign file asks its owner for it in a note. It does not edit the file.

### What each ticket must prove

| | Proof beside the common limits |
| --- | --- |
| T0 | Media review and Needs You are unchanged: all their web and Mac tests pass, and their pages are the same picture for picture. With all switches on Native there is no web process. Hostile requests are refused: unknown kind, extra field, foreign ticket, old revision, wrong frame. The import test fails when a signing module imports WebKit. If CL-863 A has not done it, the route test in `routes.rs` is repaired: it still expects 20 paths where CL-893 made 27, and its sample does not replace `{i}` |
| T1 | Browser and owner web return the same JSON. Without `more=1` the two replies that Media review reads are byte for byte the same. A second project, a missing right, a revoked grant and a Trash ticket reach no reply and no 304. A private field in a stored record appears in no reply. Fixed statement counts, `sql_plans` without a new exception. A batch change and a Triage note arrive as live changes. Archived projects can be read, and cannot be written or streamed |
| T2 | First pictures of five main states in light and dark, with a UI review before the rest. The 1,500 tickets of CL-695. 100 live changes while a row has the focus. Each filter against the native list with the same answer: the same tickets in the same order. Old saved views appear. The browser stores no search text |
| T3 | First pictures of a ticket, a Draft, a blocked one and a closed one, with a UI review before the rest. Shared cases for text and test results in Swift and Rust, with one wrong rule that must fail. Hostile text: markup, scripts, `javascript:` links, an address that stands in no delivered text, bidirectional marks, entities, 2,001 elements. No digest or ID outside Details, checked by a test over all example replies |
| T4 | A changed receiver stops the note. A lost answer leads to one note. The draft survives a reload, a drop and a restart. A dropped file shows the page nothing. The browser can send a plain note and nothing else |
| T5 | Every change with a held answer and a second press. The panel refuses presses at 399 ms and in a double click. A change of the ticket behind an open panel refuses. Cancel and reopen need their reason |
| T6 | 200 tickets, some refused, applied, undone. A Triage member that leaves between preview and apply. One status for all members, or for none. Epic progress equals the native number |
| T7 | A claim credential never reaches the page, checked with marked values in every reply and log. No control for a verdict or a ticket's own requirements exists. **Start in T3** and **Open in T3** stay hidden. A finished conversation is claimed as stopped only on proof |

CL-864 itself then checks the whole: every row used by a reviewer who did not build it, the [limits](#limits-to-meet) against the native pages, keyboard and VoiceOver, and light and dark pictures of both versions for the owner.

### Order in practice

- **After CL-863 A to D.** Their files are the ones that T0 needs: A owns `server/`, B `apps/web/`, C `ChecklistSharedWeb/` and `App/`, D `Package.swift`. T0 therefore has three commits, each started when its part is free:

| Commit of T0 | Starts after | Then can start |
| --- | --- | --- |
| Contract: reads, records, decoders, example replies, new crate | CL-863 A, and CL-744, which also changes `Cargo.toml`, `Cargo.lock` and the crate map | T1 |
| Page: files, registry, routes, edge copy | CL-863 B | |
| Mac: surface, modules, switches, menu | CL-863 C and D | T2 to T7, with the commit above |

- **If tickets should come before Needs You,** the first commit of D and the surface part of C move into T0, with the names and the interface of CL-899. There is never a second host.
- **Files allow seven workers at once. Build places do not.** The Mac has one warm build tree, and T2 to T7 all need it. Run at most four of them together: first T1, T2, T3 and T5, then T4, T6 and T7. Web and Rust tests run while the Mac is busy.
- T2 to T7 work against the example replies of T0 until T1 is in. The first combined round runs all of them against the real server chain.
- Release: edge rules, then server, then web, then the Mac app. New pages with an older server show what that server sends.
- Each ticket can ship alone behind the switch. The switch stays on Native until the owner decides otherwise.

## Open points

| Point | Why it is open | Default |
| --- | --- | --- |
| The owner's answer to CL-862 | Everything here depends on it | Nothing starts |
| Archived projects in the browser | It widens what the reader may read, within the owner's direction of 13 December ("the same things as the Mac app") | Reading only, with its own review |
| One press to send a note to the shown receivers | The Mac app asks once more today | One press for the usual receivers, confirmation for everything else. The audit of T4 decides |
| Quick panels in place of sheets | New native controls. The audit of T5 must try them with a hostile page, as in CL-861 | On. If it fails, the page opens the present sheets |
| `⌥⌘↑/↓` in a browser | Whether browsers use it was not tested | Not taken. `↑` and `↓` do the same |
| Row heights and pane widths | No prototype was drawn | Measured in T2 and T3 |
| Links and HTML blocks in a browser | The present contract forbids both. Opening them would need a change of that contract with its own security review | Text only, as today |
| The surface interface | It must be open to other modules, or the Tickets surface has no place to live | CL-863 C makes it `package`. Else T0 does |
| Windows | No host and no audit | Reading only |
