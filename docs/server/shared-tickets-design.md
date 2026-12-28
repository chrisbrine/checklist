# Shared Tickets, Epics and Triages

The design, the read contract and the ticket split for the shared pages of tickets, Epics and Triages on the web, on the Mac and later on Windows.

| | |
| --- | --- |
| Ticket | CL-900 "Design shared Tickets, Epics, and Triages UI, host/read contract, and parallel ticket split (CL-864)", in CL-T170 "Pass 42 · One shared version for web and Mac" |
| Prepares | CL-864 "Work with tickets, Epics and Triages on shared pages on the Mac: lists, details and the daily changes" |
| Builds on | [Architecture and security rules](shared-mac-web.md) (CL-857), [design tokens and building blocks](shared-ui-design.md) (CL-891), [host, strip and modules of Needs You](shared-needs-you.md) (CL-899), [function map](shared-mac-web-functions.md), [web client](web-client.md), [Mac contract](ui.md). Where this page and CL-857 differ, CL-857 wins. For the Mac host, CL-899 wins |
| Status | Design and implementation contract. The nine parts are CL-913 through CL-921. Shared and Native still require the paired measurements and independent qualification below before a default changes |
| Gate | No answer of the owner is awaited. On 26 December 2026 the owner gave the comparison of CL-862 "Let the owner compare the shared Media review page with the native one, and get a yes or no for the rest" to an independent agent, and let the work run in parallel. CL-862 says so since its acceptance revision 2, and CL-863 and CL-864 have no prerequisite any more. What remains is an order of files: T0 needs the files of [the tickets of CL-863](#order-in-practice) |

Code facts come from local `main` at `5ca62b89` and, for the points of the first review, at `90dc6a31`, both of 26 December 2026. The host follows CL-899 as revised in `4912a554`.

## The design in eight decisions

1. **The list is the page.** One line for each ticket. A second line appears only when something needs to be said about it.
2. **A section says the status once.** Rows under "Review · 6" do not repeat "Review".
3. **One pane, no empty column.** The details open beside the list and stay open while you go through it. With nothing open, the list has the whole width.
4. **Press the fact to change it.** Status, priority, tags, assignee and Epic are changed where they are shown. Two presses replace five or six.
5. **One ticket, one strip.** On the desktop a native strip at the bottom names the open ticket and holds the note field, the receipt and Undo. It is the strip of Media review and Needs You, with their controls and their rules.
6. **The page asks, the app signs.** The page can only name a displayed ticket and a kind of change. Everything that changes something is drawn, checked and signed by native code. **Opening a panel or a sheet signs nothing, sends nothing and starts no other app.** That needs a real press on a native button.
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

The tickets in the drawings of this page are examples. Their states and waits are invented.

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

**Heights are measured, not assumed.** The text of a row decides its height, together with the width of the list, the text size and the kind of pointer. No height in rem is a rule. Today the web counts every row as 46 px and draws all members of an open Triage.

| Form of a row | Lines | Estimate at 15 px root, fine pointer | Coarse pointer |
| --- | --- | --- | --- |
| Wide, one line | Title and facts | 2.3rem, 35 px | 44 px |
| Wide, two lines | The same and the second line | 3.5rem, 53 px | 53 px |
| Narrow, title of one line | Title, facts | 3.4rem, 51 px | 51 px |
| Narrow, title of two lines | Two of title, facts | 4.7rem, 71 px | 71 px |
| Narrow, everything | Two of title, facts, second line | 5.9rem, 89 px | 89 px |

- The estimates only place rows that are not drawn yet. They come from line heights and padding. For each form the page measures one hidden sample, and it does so again when the width class, the text size, the zoom or the pointer changes.
- A drawn row is measured by a `ResizeObserver`, and its height is kept by project and ticket ID. A row never gets a fixed height, so no text is cut at 200 percent zoom or 180 percent text.
- `min-height` of a row and of every control is `--hit`, which is 1.95rem for a fine and 44 px for a coarse pointer. Two targets of one row do not overlap.
- **A correction never moves what the owner looks at.** The first visible row, or the focused one when it is visible, is the anchor. When a height above it turns out different from its estimate, the scroll position changes by the same amount in the same frame.
- The page places rows outside the window by these heights, also inside open Triages.

**Narrow and touch.** Under 48rem a row has the title in up to two lines, then key, assignee and age, then the second line when there is one. **Filter**, **View** and the pills stay above the list, and the pills wrap.

**A held list.** The list is held while the pointer is over it, a row or its menu has the focus, a finger is on it, it still scrolls, for one second after a touch, and while Select is on.

| While it is held | |
| --- | --- |
| Changes at once | State sign, key, title and facts, when the new text fits in the present height of the row. A new state always shows at once, because the sign and its word need no more room |
| Waits | A new, moved or removed row, a second line that comes or goes, a title that needs another line. The row keeps its height until then |
| Shown | One quiet line: "6 changes · Show". A row that waits counts in it |
| Ends | **Show**, or when nothing holds the list any more. All waiting changes come in one step with the anchor rule. A change of zoom, text size or window width by the owner measures again at once, held or not |

This is `heldPage` of the Mac app, with heights added.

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
| Open, Closed, Trash | Closed has the pills Done, Canceled and Archived. Done and Canceled are two sections with their own sign and word. An archived ticket shows which of the two it was. Trash has no pills | 1 |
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
| Head | Key, title, previous and next, **⋯** and close. In a browser a press on the key copies it. On the desktop the key stands as a button in the [strip](#the-strip) |
| Fact line | State, priority, assignee, Epic, tags. On the desktop each is a button, and an empty one reads "Assign…" or "Tag…". In a browser each is plain text, and an empty one is left out |
| Next step | One sentence and at most one button, see [below](#the-next-step) |
| Four parts | **Ticket**, **Notes**, **Files**, **Work**, with counts. They are the four panels of the Mac app, so a restored window opens the same one |
| Ticket | Attention, brief, acceptance, open requests, links, then **Details** |
| Files | The linked files, also cleaned and missing ones with their reason. Then, folded, **Earlier files**: the ones whose link was removed. On the desktop **Add…** and **Find a file by ID…** |
| Work | Submissions, attempts, reviews, conversations, then **All source runs**. On the desktop **Find a source run by ID…** |
| Details, folded | Kind, dates, reason of the status with its author, revision, IDs. **Copy** on each ID |
| ⋯ | Edit…, Links…, Archive…, Open project settings, Show in the native page. Removing commands come last, in `--danger` |

A Triage and an Epic open in the same pane with the same head. Back goes through the opened records, at most 16, as `WatchNavigation` does.

#### The next step

One pure function in `next-step.js` picks the sentence. Its only input is one reply, the ticket detail: the [`step` record](#the-step-record) and the reason of the status, which the server reads in one snapshot. It never joins two replies, so a claim, a request and a gate of different moments cannot meet in one sentence. The browser shows the sentence without a button.

The function goes down the lines and takes the first one that is true.

| When, from `step` | Sentence | Button on the desktop |
| --- | --- | --- |
| `owner_requests` is more than 0 | "A question waits for you." | **Answer in Needs You** |
| `life` is `trash` | "This ticket is in Trash." | None |
| `life` is `archived` | "Done, archived on 3 December.", "Canceled, archived on …" or only "Archived on …", as `closed_as` says | Unarchive… |
| `canonical` is there | "This is a duplicate of CL-12." | **Open CL-12** |
| `closed_as` is `done` | "Done on 24 December." | Reopen… |
| `closed_as` is `canceled` | "Canceled on 24 December.", with the reason | Reopen… |
| `readiness` is `draft` and there is a brief | "Not ready for pickup yet." | **Mark Ready** |
| `readiness` is `draft` without a brief | "Write a brief before this can start." | **Edit…** |
| `waits_for` is there | "Waits for CL-862 …" | **Open CL-862** |
| `holder.is_owner` | "You are working on this." | **Submit evidence…** |
| `holder` and now is after `holder.quiet_after` | "No sign of Painter for 40 minutes." | **Check stopped work…** |
| `holder` | "Painter works on this." with the wait and progress | None |
| `owner_can_start` | "Yours to start." | **Start my work** |
| `release_hold` is there | "Held for release set R12." | None |
| `gates.open` is more than 0 | "Waits for a review." | Prepare review… |
| `can_complete` | "Ready to complete." | **Check and complete…** |
| `can_pick_up` | "Ready for pickup." | None |
| Anything else | The reason of the status, or nothing | None |

**What is missing is never guessed.** `step.known` names every input that the server has checked for this reader. For those, `null` means that there is none. An input that is not in `known` is not known.

- **An unknown input ends the walk at its line, and `owner_requests` is no exception.** There is then no sentence and no button. A question may wait for the owner, and "Mark Ready" on that ticket would be wrong advice. The facts of the ticket stand above in any case.
- `owner_requests` is a number whenever it is in `known`, and `"0"` means that no question waits. It is left out when the reader lacks `needs_you_read`, and also when its read failed. The page cannot tell these two apart, does not try, and says nothing about a hidden question. A reader without that right therefore gets no next step.
- An older server that sends no `step` gives none either.
- A closed ticket whose category is neither done nor canceled gets the name of its status, never "Done".
- A holder without a name is "an agent".
- The clock decides only the line about a quiet holder. The page compares `quiet_after` with its own time and draws again at that moment, so a stored answer never says it too late.

A quiet holder is never called stopped. Only the check can prove that, and silence never frees a claim. **Check and complete…** also stays under Work whatever the sentence says, as in the Mac app. The host decides again whether the change is possible. The function only picks what is shown.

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

A press opens the native bulk sheet with that kind of change chosen. **It opens without a preview.** The preview is a signed command of its own today, because the server freezes the selection with it. So the owner asks for it:

1. **Status…** opens with **Queue** chosen, as the sheet does today. It also offers Mark Ready, Back to Draft, Defer, Block, Cancel… and Reopen…. The other kinds have their present choices, and **Archive…** opens with Archive chosen.
2. **Preview** is a guarded button. The sheet then lists what will change and names every ticket that cannot, with its reason.
3. **Apply to 11 eligible tickets** is the only filled button and appears after the preview. In a project, **Select** also offers **Undo…** for the latest receipt and **Recover…** for pending work.

A change of the choice or of the selection drops the preview, and Apply goes away with it. Limits stay: 200 tickets, one project. Mark Ready and Back to Draft are [new for several tickets](#ready-for-several-tickets).

### Epics and Triages

| Page | Content |
| --- | --- |
| Epics | Search, **Archived**, New Epic…. One line for each Epic: name, a thin progress line, "9 of 14 done". Two lines of its brief in the spacious layout |
| Epic | Head, brief, progress, tickets with Open and Closed. ⋯ holds Edit…, Move tickets here…, Move tickets out…, Archive… |
| Triages in the list | Closed by default, with the counts of each state for all members, from `status_counts` and never from the loaded rows. With a filter the head also says "3 of 60 match". The name opens it, **›** opens its details. Purpose, then members by state |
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
| Copy the key | 2 | **1** in the strip, 2 in the list |
| Archive `n` selected tickets | `n` + 6 | `n` + **3** |
| Queue `n` selected tickets | `n` + 4 | `n` + **3** |
| Open a link that stands in a text | 1 | 2 |

The three presses of a bulk change are the kind, **Preview** and **Apply**, for the choice that the sheet opens with: Queue for a status, Archive for an archive. Any other choice adds the presses of its picker, as in the Mac app today. Archive and cleanup, removing a link, canceling, finishing an orchestration and every bulk change keep their confirmation.

Two things cost more than the smallest number, on purpose. A link needs a second press, because the first one happens on the page and [proves nothing](#leaving-the-app). A preview needs its own press, because it signs.

### Keys

| Key | Action | Desktop | Browser |
| --- | --- | --- | --- |
| `⌥⌘↑` `⌥⌘↓` | Previous or next ticket in the visible order, also through open Triages | Navigate menu, then `move` of the page | `↑` `↓` in the list |
| `Return` | Open the focused row | Page | Page |
| `Space` | Show the files of the focused row in the inspector of the page. In Select it marks the row | Page. Quick Look is one press further, in the [native panel](#leaving-the-app) | Page inspector |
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

- The list is a `grid` with one row for each ticket. The accessible name of a row holds key, title, state, priority, assignee, second line and age, in this order. `aria-rowcount` and `aria-rowindex` count all rows, also the ones that are not drawn.
- **A row keeps its element.** An update changes text inside it and never builds the row again. So the focus stays, and the cursor of VoiceOver, which a page cannot see, keeps its place. The focused row stays in the document also when it is scrolled out of the window.
- A section heading is an `h2`, a Triage an `h3`. The details are a `region` named by the title.
- A live change speaks only when it concerns the open ticket or the focused row. "6 changes" is spoken once.
- When the focused row leaves the list, the focus goes to the next row, else to the one before, else to the search field, and the page says so. Focus alone holds the list, so this happens only after **Show** or when the ticket is gone.
- The panels, sheets and the strip are native controls. VoiceOver reaches the strip as the next region after the page.
- Titles, names of statuses, tags, files and agents are plain text without direction marks, on the page and on native controls.
- 200 percent zoom, 180 percent app text and 320 px width lose no function and never scroll sideways. Wide tables and code scroll inside their own frame.
- Shapes, borders and `Highlight` carry state and selection in forced colors.

**Checked in T2, in Chromium and WebKit, with long and short titles in Latin and Japanese text:**

| Case | Must hold |
| --- | --- |
| 320 px, 375 px and 700 px wide | No text cut, no sideways scrolling, every target of a coarse pointer at least 44 px in both directions |
| 100, 200 and 400 percent zoom, 100 and 180 percent text | The same, and the anchor row stays at its place through the change |
| Touch: press, long scroll, press during a live update | The pressed ticket opens and no other. No row moves under the finger |
| Keyboard: 200 steps through 1,500 rows with 100 live changes | The focused ticket stays the same one, stays visible and is spoken once |
| VoiceOver on the Mac: the same walk, and a change of the row under its cursor | The cursor stays on the ticket. A changed state is spoken only on that row |
| A row that gets its second line while the list is held | The height stays, the count grows by one, **Show** brings it without a jump |

## Web, Mac and Windows

One build. The page asks for capabilities and never for a platform.

| | Browser | Mac | Windows, later |
| --- | --- | --- | --- |
| Reads | Gateway | Installed client, `/v1/owner/web` | Its own paired client |
| Changes | Plain note only | Native panels, sheets and strip | None until its own audit passes |
| Fact line | Text | Buttons | Text at first |
| Note field | Web form, page memory | Native strip, durable draft | Native, when built |
| Saved views | This browser | This Mac | This computer |
| Files | Inspector, Download | Inspector, then a native panel with Quick Look, Open in… and Finder | Inspector, its own preview |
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
| Changes that matter | Tickets, Triages, batches, Epics, taxonomy, projects, notes, and [requests, files, links, attempts and reviews](#what-makes-an-answer-old) |

- The rules for a foreign project, a revoked one, an old view and a browser link are those of [CL-899](shared-needs-you.md#several-pages-several-projects). A window has one web view at a time, as today.
- **What this page asked of CL-863 is now in CL-899.** `PageSurface` is `package` and is registered from outside, so the Tickets surface lives in a module of its own and changes nothing in `ChecklistSharedWeb`. A surface gets a `PageReader` and not the `ChecklistClient`: it can ask for a listed read and for the bytes of a listed file, and nothing else. `ChecklistTicketPages` registers the surface.
- `open_ticket` of Needs You opens the shared ticket when its switch is on Shared. Until now it opens the native one.
- An owner request opens through `openInbox` with project, kind and ID, as CL-899 repairs it. Today such a link fails.
- The app may ask the page for `refresh`, `move`, `select` and `find`, as on Needs You, and for `back`, `close` and `preview`. None of them changes anything.

### What the page may ask

Every request carries the view, its number, the `project_id` and only the fields of its line. The host resolves all of them against replies that it delivered to this view. Unknown kinds and fields are refused. **No kind signs, sends, retries, writes to the pasteboard or starts another app.** Each one opens a native view, reads, moves the page or keeps a list setting of this window. So a hostile page has nothing to call. The last column names what the owner can then do with a press on a native button.

| Kind | Fields | What the host does | Commands that the native control can sign |
| --- | --- | --- | --- |
| `ticket_selection` | `task_id` or `triage_id`, `revision` | Reads the record itself and draws the strip. The ticket page publishes the drop target only after replacing the visible detail. | `message_send`, and Undo of the last change |
| `deselect` | | Clears the strip | |
| `ticket_change` | `task_id`, `revision`, `what` (status, priority, tags, assignee, epic), `anchor` | Quick panel | `task_transition`, `task_edit`, `group_membership` |
| `ticket_form` | `task_id`, `revision`, `form` (title, brief, acceptance, links, archive) | The present sheet, at that field. The archive sheet opens [without its preview](#opening-is-not-pressing) | `task_edit`, `task_link`, `attachment_cleanup_preview`, `task_archive` |
| `new_ticket` | `epic_id` or empty | New Ticket sheet | `task_create`, `epic_create`, `attachment_add`, `attachment_reference_save` |
| `note`, `note_correct` | `message_id` for the second | Focus in the note field, or the correction sheet | `message_send` |
| `files_add` | `task_id`, `revision` | Finder panel, paste, drop and file queue. The Add button carries the revision it rendered. The host refuses a mismatch before opening the file queue. Drops use the committed ticket selection. The native form rechecks the revision before upload. | `attachment_add` |
| `file_manage` | `task_id`, the handle of a file or of an earlier file | Description, unlink, restore link, keep original, release hold. The sheet reads the link again and refuses when its revision is not the displayed one | `attachment_update` |
| `file_lookup`, `source_lookup` | `task_id` | The present forms "Find attachment link" and "Source execution", with an empty field. The ID is typed there. The page gives none | `attachment_update` for the first |
| `handles` | `task_id` or `message_id` | Returns the handles of the files, earlier files and links in what it delivered for this record | |
| `hand_out` | The handle of a file or link | The [native panel](#leaving-the-app) with that file or address | |
| `row_menu` | `task_id`, `anchor` | A [native menu](#the-menu-of-a-row) with Open and Copy Key, for a displayed row in the front window | |
| `copy_text` | `task_id` or `message_id`, `part` (source, id) | The same native panel with the whole text and **Copy** | |
| `group_form` | `group` (epic, triage), `group_id` or empty, `revision`, `form` (new, edit, archive, members, move_in, move_out, status, orchestrate, finish) | The present group sheets. `orchestrate` only copies an instruction | `epic_create`, `epic_edit`, `triage_create`, `triage_edit`, `group_membership`, `triage_transition`, `triage_orchestrate` with `finish` |
| `bulk_form` | `task_ids` (1 to 200) and `change` (status, tags, assignee, epic, triage, archive), or `change` alone for undo and recover | The bulk sheet with that kind chosen and [no preview](#opening-is-not-pressing) | `task_bulk_edit`, also for its preview, `task_bulk_undo` |
| `work_form` | `task_id`, `revision`, `form` (start, checkpoint, submit, decision, release, acknowledge, recover_claim, check_stopped, complete) | The present work sheets | The commands of `WorkReviewCommand` |
| `review_form` | `task_id`, `form` (prepare, retry, inspect, waive, release), the ID of the request or finding | The present review sheets | `review_request`, `finding_waive`, `work_release` |
| `handoff_form` | `task_id`, `form` (codex, manual, access) | The present provider sheets | `task_handoff_prepare`, `connection_allow`, `connection_revoke` |
| `open_request`, `open_project`, `native_sheet`, `native_page` | The ID, or the name of the sheet (project_settings, requirements) | Native navigation | |
| `view` | Empty to read, or `query`, `open` and optional `project_id` to report | Shares filters and the stack of open records with the active window | |
| `saved_view` | `form` (list, apply, save, update, remove, defaults), `id` or `name` | The app's saved views, with a confirmation to remove | |
| `place` | At most 8,000 bytes | As today | |

An empty `view` request returns the current `tab`, `project` (empty for All Tickets) and JSON strings `query`, `open` and `openTriages`. The host also sends this snapshot with `select` when native navigation changes and returns it after applying a saved view or project defaults. The page restores up to 16 open records from root to current, scoped by project, kind and ID. An empty array clears the previous selection or expanded Triages. Search travels only in the window query. On Epics the query carries the Epic search and whether to include archived Epics. The app confirms removal of a saved view once.

One field has at most 8,192 bytes, as today. `task_ids` gets its own limit of 131,072 bytes, so that 200 IDs of 512 bytes fit. While a native panel or sheet is open, a further request for one is refused and changes nothing in it.

### Opening is not pressing

A request of the page can be forged. So opening has no effect that outlives the view.

| Sheet or panel | On opening | A signed command starts |
| --- | --- | --- |
| Quick panels, Edit, Links, New Ticket, group sheets, Members, Status for all, Orchestration | Reads, and its own saved draft or pending command from this Mac | On its last button |
| **Archive** | Reads the ticket. Shows "Preview what will be cleaned up" | **Preview** signs `attachment_cleanup_preview`, **Archive** signs `task_archive` |
| **Bulk** | Reads the choices | **Preview** signs `task_bulk_edit` with `preview`, **Apply** signs it without |
| Work, decision, review, waive, release, access | Reads, and its own draft. The review form asks `review_prepare`, which is a read without a signature | On its last button |
| Hand-out panel | Checks that the handle still belongs to the view | Never |
| Row menu | Nothing | Never. Copy Key writes the key only when it is chosen |

- Today `TicketArchiveSheet` asks for its preview as soon as it appears, through `.task(id: target.revision?.version)`. That start stays for the native page, where a real press opened the sheet. A sheet that was opened by a request of a page gets `entry: .page`, and then nothing starts by itself, also not after a change of the revision.
- **Preview** and every last button of a sheet with `entry: .page` is a `CommitButton`: 400 ms of rest, all keys and buttons released, one fresh press.
- A pending command from before is shown with **Check receipt**. Opening does not check it.
- **Proof, one test for all kinds.** A scripted page asks for each kind of the table, waits two seconds, asks again with the same and with an older number, reloads, and asks again. A recording client and a counting signer then show zero admissions, zero signatures, zero new lines in the journal, zero writes to the pasteboard and zero calls to open anything. The test takes the kinds from the list of the code, so a new kind is in it by itself. *Fault that must fail it:* give the archive sheet its old start.

### The menu of a row

Every row has a **⋯** button. It shows with the pointer or the focus on the row, and always for a coarse pointer. Its name is "Actions for CL-12", and it says that it opens a menu.

| Way | Desktop | Browser |
| --- | --- | --- |
| Press on **⋯**, by pointer, by `Return` or `Space`, or by VoiceOver | Native menu at the button | The page's own menu |
| Secondary press on the row, `⇧F10` | Native menu at the pointer or row | The page's own menu |

- All of these ways send the same `row_menu`. It does not ask for the real press that the [host](shared-needs-you.md#what-the-page-may-ask) can demand for a kind, because VoiceOver can press a button of a page without a mouse or key event that the host sees. It needs none either: opening the menu changes nothing.
- The items are native. No item is chosen when the menu opens, and a choice in its first 400 ms is ignored. So a menu that a hostile page puts under a press takes nothing from it. While a menu, panel or sheet is open, a second request is refused.
- After it closes, the focus is on **⋯** or on the row, where it was.

*Test:* each way opens the menu on the ticket of its row, with keys alone and with VoiceOver. A scripted page that asks a hundred times opens at most one menu at a time, and the pasteboard stays as it was.

### Leaving the app

Quick Look, **Open in…**, **Show in Finder**, an address on the web and the pasteboard are outside the page. That a file or an address was displayed proves only that it exists. It does not prove that the owner pressed.

1. **A handle for each target.** With every reply that it delivers, the host lists the files and links in it. Each gets a random number of 128 bits, valid for this view and this generation. It is bound to the exact record: project, ticket or note, attachment, version and digest, or to the exact address. The page gets them with the request `handles`, because a surface answers requests and cannot add to a reply. The reply itself stays byte for byte what the server sent.
2. **The host finds the links.** It reads the text that it delivers by the rule in `links.json`, the common cases of host and page. Only `https` without a user name, password or control character gets a handle. The page draws a link when its address has one, and it can name only the handle. A page never sends an address.
3. **`hand_out` opens a native panel** in the same window. For a file it shows name, size, type and version. For a link it shows the whole address with its host in bold, without direction marks and with every character outside ASCII also in its encoded form. Below stand the actions that fit: Quick Look, Open in…, Show in Finder, Open link, Copy.
4. **Each action is a trusted button** with the rest and release rules of the strip. It takes the target from the panel and not from the page. The file is checked for version, size and digest first, and its copy is released when the preview closes.
5. The panel has no default button. `Return` does nothing until the owner has moved to a button.

**Proof.** A scripted page sends `hand_out` for a valid, displayed file and link, once and a hundred times, and then clicks, presses `Return` and posts events by script. The recorder of the opening calls, of Quick Look and of the pasteboard stays empty. An unknown handle, one of an earlier generation, one of a file that is no longer linked and an address in place of a handle are refused. *Fault that must fail it:* let the request open the target when its handle is valid.

In a browser nothing changes: an address is text with **Copy**, and a file has **Download**, both by the browser's own press.

### How a change is kept safe

| Rule of CL-857 | For tickets |
| --- | --- |
| Intent only | The page sends no new value, text, command name or command ID. The new status, tag or worker is chosen in native controls |
| Displayed facts | The host keeps a list of the tickets, groups, notes, files, earlier files and findings that it delivered to this view, with their revisions (`DisplayedTickets`). A request for anything else, or for an older revision, is refused, and the page reads again. For `bulk_form` the host takes revisions from this list, never from the page |
| Native drawing | A quick panel is a native view in the same window, above the web view. Its first line is key and title of the ticket. `anchor` is only a wish. The host keeps the panel whole inside the page area and never over another native control |
| Settle, release, one press | Panels, the strip and the buttons that sign, preview or hand out in every sheet that a page can open take a press only after 400 ms of rest, after every key and button was released, and never as part of a double click. This is the same `StripGuard` as on the other pages, from `ChecklistTrustedControls` |
| Check again before signing | The present checks stay: the ticket is read again, its revision must be the one shown, and the chosen status, tag, worker, policy or Epic must still be allowed |
| One journal | One pending command for each form and target, shared by all windows and by the native page. A lost answer shows **Check receipt** and resends the same command. No new ID is made on a reload |
| Browser authority | The independent test with four literal names must stay green |
| Same arguments | Shared and Native open the same form with the same draft, so they sign the same arguments. The files `note-cases.json`, `edit-cases.json`, `group-cases.json` and `work-cases.json` hold one case for each kind of change, as `request-cases.json` does for answers |

**The note field is native.** The strip shows who will get the note before you send it, and the signature is bound to exactly these receivers. When they change, nothing is sent and the strip shows the new ones. A changed audience, a mention, an owner direction, a correction and a retraction keep their confirmation.

**Files dropped on the page** go to a native drop target above the web view. On a ticket they open Add files, on the list New Ticket. The page gets no path, name or byte of a dropped file.

**Residual risk.** A local process with the macOS Accessibility permission can press native controls, as CL-857 records.

### The strip

| State | Content |
| --- | --- |
| A ticket or Triage is open | Its title, which takes the automatic focus and does nothing · its key, a button that copies it · note field, one line, up to six while typing · "To Painter and the orchestrator ▾" · Files · **Send** |
| After a change | "Moved to Blocked · Undo" for eight seconds, longer under the pointer or with focus |
| No answer yet | "It is not certain that this change arrived." · Check receipt |
| Refused | The reason in one sentence, and **Show again** opens the form with the draft |
| Nothing is open | Hidden, unless a receipt or an uncertain change is left |

Undo exists where it exists today: a status change from Queued or Canceled, an archive and a bulk change.

### Ready for several tickets

Row 64 adds bulk changes of readiness to the service and the native sheet. The [live command contract](../mcp-contract.md) describes preview, apply and Undo.

| Part | Work | Ticket |
| --- | --- | --- |
| Server | A kind `{"kind":"readiness","to":"ready"}` or `"draft"` for `task_bulk_edit`, with `preview`, one receipt, and `task_bulk_undo`. New file `bulk/readiness.rs`. The catalog names the kind | T1 |
| App | **Mark Ready** and **Back to Draft** in `TicketBulkForm`, for the Shared and the Native page | T6 |

- **The rule of one ticket is the rule of many.** Both call one function: Ready needs a brief (`NOT_READY`), and a replaced ticket is refused. A closed, archived or trashed ticket, and one that already has the wanted readiness, is not eligible. The preview names each with its reason.
- The status does not change. A Draft with the status Queued becomes Ready and stays Queued. That is why it then counts under "Ready".
- **Undo** sets back the readiness that each ticket had, only for tickets whose revision is still the one of the receipt. It names the others.
- An older server answers `INVALID_INPUT`. The sheet says "This server cannot do that for several tickets yet" and keeps the selection.
- Agents get no new right. They can already change readiness one ticket at a time. **The browser gets nothing:** its four commands stay.

*Test:* five tickets in one change: a queued Draft with a brief, one without, one that is Ready already, one that is Done, and one that another worker changes between preview and apply. The first becomes Ready, stays Queued and can be picked up. Each other one is named. Undo makes the first a Draft again.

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
| Counts by state of a Triage | One total and "one status, several or none". The native row has `member_status_counts` | `status_counts`, and `matched_counts` with a filter |
| Orchestration state, member intervals | Label only | Fields and one read |
| Batches | Native only | Two reads |
| Triage notes | `history` takes only a ticket | `triage_id` |
| Epic progress and search, whole brief | Count of tickets, short summary | `completed_count`, `text`, `archived`, `epic_id` |
| Facts for the next step | Spread over five replies of different moments, and the claim of the owner in none | One `step` record in the ticket detail |
| Requests of a ticket | Only through all of Needs You | One read |
| Whole note with rich blocks, corrections | The first 2,048 characters | One read |
| Delivery receipts | One word | One read |
| Health, quiet work, attached conversations | Native only | One read |
| Files whose link was removed | Left out by `NOT a.unlinked`. The app finds one by its ID | One read without bytes |
| Submissions with checks, measures and playtest bundle | Manifest ID and digest | Two reads |
| Source runs, also without a submission | The app finds one by its ID | One read |
| Test results | A file | Page only, parsed from the file |
| Archived projects | Hidden from the browser by the grant query | See [archived projects](#archived-projects) |

### Changed reads

| Path after `/v1` | New query names | New fields, all optional |
| --- | --- | --- |
| `/tickets`, `/projects/{p}/tickets` | `filter.view.surface` also `trash` | In the row: `trashed`, `status_reason`, `waits_for`, `waits_count`, `waits_ids`, `waits_more`, `request_count`, `file_count`, `entered_at`, `created_at`, `planned_kind`, `quiet_after`. In a Triage: `status_counts`, `matched_counts` |
| `/projects` | `state=archived` | None |
| `/projects/{p}` | `more=1` | Only with `more=1`: `default_view {group_by, order_by}` |
| `/projects/{p}/triages` | `state=current\|past\|all`, `text` | `status_counts`, `orchestration {state, connection, progress, started_at}`, `created_at` |
| `/projects/{p}/epics` | `epic_id`, `text`, `archived=true\|false` | `completed_count`, and `brief` with `epic_id` |
| `/projects/{p}/history` | `triage_id` in place of `task_id`, `kind=event\|message` | `rich`, `revision_state`, `is_own`, `related` |
| `/projects/{p}/tickets/{t}` | | `step`, `status_reason`, `acceptance_revision`, `earlier_keys`, `pending_rules`, `requirements`. Also for a ticket in the Trash, whose sections stay closed as today |
| `…/relations` | | `other` (ticket reference), `satisfied`, `reason` |
| `…/attempts` | | `provider`, `is_owner`, `is_current`, `waiting`, `quiet_since` |
| `…/review` | | On a gate: `reviewer`, `rationale`, `report`, `decided_at`, `submission_id`, `is_current`. On a finding: `resolution`, `waived_reason` |
| `…/attachments` | `more=1` | Only with `more=1`: `revision` of the link, `size`, `description`, `kept`, `cleaned_at`, `is_reference`, `added_at` |

**Why two reads ask with `more=1`.** The Mac's Media review page reads these two replies, and it [refuses a field name that it does not know](shared-needs-you.md#what-the-source-shows). `default_view` and most of the new attachment fields are not in its list. Without the question the old page would fall back to Native with "Access to this project changed." Without `more=1` both replies stay byte for byte as they are.

`request_count` follows the rights: without `needs_you_read` it is `null`. A prerequisite in the Trash counts and is not named.

#### Counts of a Triage

`StatusCount {category, name, count}` is the row of `member_status_counts` of the native read. It is computed by one grouped statement for all Triages of the reply.

- `status_counts` counts **all** present members, whatever the filter says. Tickets in the Trash do not count, as in the native read. The sum equals `member_count`.
- `matched_counts` is there only when the request has a filter or a search. It counts the members that match it, by the predicate of the list itself. The page never counts loaded rows.
- At most 64 entries. More are added up as `other`.

*Test:* a Triage with 60 members in seven states, closed, with the filter Blocked and a page of 25. The head shows the counts of all 60 and "4 of 60 match". Opening it, loading more and a live change of a member that is not loaded keep both numbers right. The native head shows the same numbers for the same store.

#### The step record

```rust
record!(StatusCount { category: String, name: String, count: String });
record!(Step { as_of: String, known: Vec<String>, owner_requests: Option<String>, first_request_id: Option<String>,
    life: Option<String> /* open, closed, archived, trash */, closed_as: Option<String> /* done, canceled, other */, ended_at: Option<String>,
    readiness: Option<String>, has_brief: Option<bool>, canonical: Option<TicketRef>, waits_for: Option<TicketRef>, waits_count: Option<String>,
    holder: Option<Holder>, owner_can_start: Option<bool>, release_hold: Option<String>, gates: Option<GateCounts>,
    can_complete: Option<bool>, can_pick_up: Option<bool> });
record!(Holder { name: Option<String>, is_owner: bool, phase: String, last_sign_at: Option<String>, quiet_after: Option<String>,
    waiting: Option<String>, progress: Option<String> });
record!(GateCounts { required: String, open: String, passed: String, failed: String });
```

| Input | Where the server takes it from |
| --- | --- |
| `owner_requests` | Open requests of this ticket for the owner, by the [one rule for the count](shared-needs-you.md#one-rule-for-the-count) of Needs You. Always a number in `known`. A missing right and a failed read both leave it out |
| `life`, `closed_as`, `ended_at` | Ticket and category of its status. `completed` is done, `cancelled` is canceled, any other closed category is `other` |
| `waits_for`, `waits_count` | Required prerequisites that are not satisfied, by the rule that also gates a claim: Done, not in the Trash, not replaced. The first by its key |
| `holder` | The active attempt. `is_owner` is true only when the owner's own claim holds it. `quiet_after` is the last sign plus the limit in the work-health settings of the project. It is `null` when the check is off or the server withholds it |
| `owner_can_start`, `can_pick_up` | The function that gates `work_claim`, for the owner and for any eligible worker |
| `gates`, `can_complete` | The required gates of the policy for this kind, with their requests for the **present** submission. `can_complete` is the check of `task_complete` without its write |

- **One snapshot.** The detail already runs in one read-only transaction on one snapshot. `step` is read there by at most two more statements, never by a second request.
- The server lists an input in `known` only after it has read it. A part that fails or is not allowed leaves its name out, and the rest of the detail is still sent.
- `step` is a statement about one moment for the eye. No command is built from it. The native sheet reads the ticket again.

*Tests:* one stored case for each line of the table, one for each input taken out of `known`, and one for each pair of lines that can both be true, all in `next-step.json`. The server test makes each case in a real store and compares its `step` with the file.

*The request count, on one and the same open Draft with a brief, with every other input known:*

| `owner_requests` | Sentence and button |
| --- | --- |
| Left out, because the right is missing | None |
| Left out, because its read failed | None |
| `"0"` | "Not ready for pickup yet." **Mark Ready** |
| `"1"` | "A question waits for you." **Answer in Needs You** |

Named faults that must fail: go on to the next line when the count is unknown, take an unknown count as 0, treat `canceled` as `done`, treat a missing `gates` as passed, take the gates of an earlier submission, take the claim of another ticket of the owner.

### New reads

| Kind | Path after `/v1/projects/{p}` | Query names | Rights beside `projects_read` | Reply |
| --- | --- | --- | --- | --- |
| `TriageStays` | `/triages/{g}/stays` | `state=current\|past`, `limit`, `cursor` | `tickets_read` | `Page<TriageStay>` |
| `TriageBatches` | `/triages/{g}/batches` | `limit`, `cursor` | `ticket_detail_read` | `Page<Batch>` |
| `BatchDetail` | `/batches/{b}` | `members`, a cursor | `ticket_detail_read` | `Detail<BatchDetail>` |
| `TicketRequests` | `/tickets/{t}/requests` | `limit`, `cursor` | `ticket_detail_read`, `needs_you_read` | `Page<RequestSummary>` |
| `TicketHealth` | `/tickets/{t}/health` | | `ticket_detail_read` | `Detail<TicketHealth>` |
| `EarlierFiles` | `/tickets/{t}/earlier-files` | `limit`, `cursor` | `ticket_detail_read` | `Page<EarlierFile>` |
| `TicketSources` | `/tickets/{t}/sources` | `limit`, `cursor` | `ticket_detail_read` | `Page<SourceRun>` |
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

record!(TicketHealth { task_id: String, project_id: String, warnings: Vec<Reason>, wait: Option<Reason>, wait_due_at: Option<String>,
    check_open: bool, last_sign_at: Option<String>, quiet_after: Option<String>, conversations: Vec<Conversation> });
record!(Conversation { label: Option<String>, provider: String, role: Option<String>, lifecycle: String, observation: String });

record!(Submission { id: String, project_id: String, task_id: String, is_current: bool, kind: String /* files, decision */,
    author: Option<String>, created_at: String, file_count: String, check_count: String, has_playtest: bool });
record!(SubmissionDetail { summary: Submission, decision: Option<Reason>, files: Vec<FilePointer>, checks: Vec<Check>,
    measures: Vec<Measure>, playtest: Option<Playtest>, sources: Vec<SourceRun>, facts: Vec<Fact> });
record!(FilePointer { attachment_id: Option<String>, name: String, version: Option<String>, sha256: Option<String>,
    availability: String, role: Option<String> /* build, state, screenshot, log */ });
record!(Check { name: String, result: String, detail: Option<String> });
record!(Measure { name: String, unit: Option<String>, before: Option<String>, after: Option<String>, limit: Option<String> });
record!(Playtest { scenario: Option<String>, build: Option<String>, version: Option<String>, platform: Option<String>, files: Vec<FilePointer> });
record!(SourceRun { id: String, project_id: String, task_id: String, submission_id: Option<String> /* none is a normal case */, state: String,
    kind: String, result: Option<String>, started_at: Option<String>, finished_at: Option<String>, facts: Vec<Fact> });
record!(EarlierFile { id: String, project_id: String, task_id: String, revision: String /* of the link */, name: String, size: Option<String>,
    description: Option<String>, added_at: Option<String>, unlinked_at: Option<String>, can_restore: bool, reason: Option<String> });
record!(Fact { name: String, value: String });

record!(NoteDetail { id: String, project_id: String, parent: NoteParent /* ticket or triage, exactly one */, parent_id: String, author: String, origin: String,
    created_at: String, purpose: Option<String>, action_requested: Option<String>, reply_state: Option<String>, text: String,
    content_json: Option<String> /* exact stored text */, content_verified: bool, is_own: bool, revision_state: Option<String>,
    revisions: Vec<NoteRevision>, more_revisions: bool, related: Vec<TicketRef>, files: Vec<FilePointer>, request_id: Option<String> });
record!(NoteRevision { id: String, kind: String /* correction, retraction */, text: String, content_json: Option<String>, author: String, created_at: String });
record!(Delivery { id: String, message_id: String, recipient: Option<String> /* only with agents_read */, role: Option<String>, state: String, created_at: String,
    queued_at: Option<String>, acknowledged_at: Option<String>, addressed_at: Option<String>, waived_at: Option<String>, steps: Vec<Reason> });
```

- `Fact` carries what stands under **Details** or **Verification info**: revisions, digests, manifest IDs. The server names each one in plain words. The page prints them as they come.
- The [conventions](shared-ui-design.md#shapes) hold: decimal strings, RFC 3339 times in UTC, `null` for a missing value, records built from closed structs.
- Pages have at most 50 rows. Lists have at most 256 KiB, except `Submissions`. Details have at most 4 MiB. A page that is too large returns fewer rows and a cursor.
- Bounds, each kept by the server and checked by the decoder: 100 revisions of a note, 32 rich blocks, 200 checks, 200 measures, 1,000 files in a submission, 50 source runs, 100 conversations, 100 warnings, 40 facts, 100 steps of a delivery. The server cuts a longer list and says so in a fact "More".
- `TicketRequests` uses the row of a request from `checklist-store-request-browser` (CL-863), not a copy of it.
- `ReadPath.item` already exists. `submissions/{m}` uses it, and it is part of `Scope::selector()`.
- A time that has passed is judged by the page: `quiet_after` and `wait_due_at` are times, not words like "overdue". A stored answer therefore never lies about the clock.

#### Files and source runs that are not on the list

The app reaches two kinds of records that no web read shows. Both ways stay, and both also get a list.

| | List on the page | Way by ID, as today |
| --- | --- | --- |
| A file whose link was removed | **Earlier files**, from `EarlierFiles`. It is the only source of that part. A cleaned or missing file that is still linked stays in the list above with its reason | `file_lookup` opens "Find attachment link" (`DetailAttachmentLookup`), limited to this ticket |
| A source run | **Sources** of a submission from `SubmissionDetail`, and **All source runs** from `TicketSources`, with "Without a submission" where that is so | `source_lookup` opens "Source execution" (`DetailSourceInspector`), limited to this ticket |

- `EarlierFile` has no version, no digest, no media type and no preview. So nothing can take it for a file: the host gives it a handle for `file_manage` only, and `hand_out` refuses that handle. The byte routes already refuse an unlinked attachment, and a test keeps that so.
- **Restore link** opens the present editor with the displayed `revision`. The editor reads the link again. When the revision is another one, or the file is linked again already, it says "This link changed" and sends nothing.
- `can_restore` is the answer of the check that `attachment_update` makes, with its reason when it is no, for example after a cleanup.

*Tests:* restore from an old page after another window restored it. An unlinked file asked by both byte routes, by an old handle and with an old validator: no byte, no name in the refusal. A run without a submission, one with an earlier submission and one of another ticket, by list and by ID.

#### Who may read a note

`Note`, `NoteDeliveries` and the history of a Triage follow the rule that the history of a ticket has today. An ID is no permission. One SQL text, `visible_note.sql` beside `owner_visible_message.sql`, holds the whole rule, and history, both note reads and the event stream include it.

1. **The note is for the owner's eyes and valid:** `owner_visible_message.sql`, and not `canonical_record_invalid`, as `browser_history_message.sql` says.
2. **Exactly one parent, and the reader may see it:** either `task_id` or `triage_id` is set. The ticket is not in the Trash and not purged. The Triage exists. A note of an Epic or without a parent is not readable here.
3. **The rule comes first.** It is the first part of the statement. Counting, revisions, deliveries, files and cursors join only what passed it.
4. **Everything else is one 404.** An unknown ID, a private note, an invalid record, a hidden or trashed parent and a note of another project give the same status, the same body and no hint. A missing right or a project outside the grant is refused as on every route, before the ID is read, so it says nothing about the ID either.
5. **No validator.** The [web contract](web-client.md#milestone-2--scoped-read-projections-and-web-workspace) gives full messages none. Both reads answer `no-store` without an `ETag`. A request with `If-None-Match` is treated like one without: the whole reply or the 404, never a 304.
6. **Nested records are checked one by one.** A correction must pass rule 1 itself. `related` names only visible tickets of this project. `files` lists only linked files of the visible parent. `request_id` needs `needs_you_read` and a request that this reader may open. What fails is left out, and no count tells that it was there.
7. **Names need their right.** `recipient`, and also `reviewer` of a gate, `label` of a conversation and the `actor` of a stay or batch, come only with `agents_read`. Without it the field is `null` and the page writes "an agent". Names that today's replies already send stay as they are. `Holder.name` is one of them: it is the `actual_assignee` of the row. A delivery to a session that no owner view shows is left out and not counted.
8. **Events follow the same text.** A note or a delivery that fails the rule sends no change, also none without an ID.

*Tests, each by ID for both reads and in the history, with and without `If-None-Match`, before and after the reader has seen the parent:* a note between two agents, a note to one session, an invalid record, a note of a ticket that went to the Trash a moment ago, a note of an Epic, a note without a parent, a foreign project, a revoked grant, a reader without `agents_read`, a correction that is private while its note is not. The refusals of point 4 are compared byte for byte.

**What never leaves the server:** host paths, workspace paths, machine names of references, claim tokens, attempt credentials, session authorization values, direction cursors, destination tokens, membership snapshots, lease and hold IDs, object keys, proofs, signatures. The native forms read what they sign through their own native routes.

### Compatibility

| Case | Result |
| --- | --- |
| New page, older server | New fields are absent and new paths answer 404, or 400 while T0 is in and T8 is not. The page leaves those parts out. The desktop offers Native |
| Older browser page, new server | The decoder drops what it does not know |
| Mac app of an earlier release, new server | It reads only replies that did not change. A test compares the two replies above and the media replies byte for byte |

### Where each route is checked

A route works only when every one of these places knows it. T0 changes all of them, each in the commit whose folder is free by then: the server part with Contract, the page and the edge with Page, the surface with Mac. The page asks for a new route only from Page on, so no route is asked before the edge knows it. Each commit compiles: in `capability()` the compiler asks for every kind, and everywhere else a kind that is not built yet falls into the present arm that answers `InvalidInput`.

| Place | What it holds |
| --- | --- |
| `ReadPath`, `ReadQuery` and `ReadKind` in `checklist-wire/src/protocol/` | Path, query names, page limits and byte limits. Gateway and server use the same code, so the gateway needs no list of its own |
| `RICH_READ_PATHS` and `capability()` in `checklist-api-identity/src/browser/routes.rs` | The right for each kind, and the same path behind `/v1/owner/web` |
| `rich.rs` in `checklist-store-project-access` | One line sends the new kinds to their crate, as `is_media_kind` does for media |
| `event_families()` and `validator_families()` in the page fence, `ticket_state()` | [What makes an answer old](#what-makes-an-answer-old) |
| `testing/edge.js` and the Fleet template | The [edge rules](#edge-rules) |
| `routes.js` and `ticket-routes.js` | Address, change class and right on the page |
| `NativeProjection` and the reads of the Tickets surface | The shapes that the Mac host forwards, for the projects of the window |
| The field names of the Tickets surface | Every name that may reach the page. An unknown one refuses the reply |
| The cursor names of the host | `next_cursor` and `more_members` are masked for one view, as `more_tickets` is today |

The Mac host refuses a path for a project outside its scope, an unlisted query name and a cursor of another list before anything leaves the app. File bytes keep their two routes. A host answers them only for files that it listed in this view, with the exact version and digest.

### Statements

- Every read has a fixed number of statements, whatever its rows contain: one for the fence, one for the page and at most two more for the parts of a detail. A test counts them for one row and for 50.
- The new row fields join `SUMMARY_PROJECTION` in one set. `waits_for` names the first open required prerequisite by key. No query runs for each row.
- Epic progress counts done tickets in the same statement as the total. Canceled ones do not count as done, and the total is the one of the native page.
- **No migration is expected.** If the plan gate asks for an index, it becomes its own ticket. Every statement goes through `sql_plans`, and the allow list does not grow.

### What makes an answer old

A row now shows requests, files and prerequisites, and the detail shows more. Their records change without any change of the ticket. Three things must then notice it: the validator, the event and the page.

**1 · The validator.** Today `fence.sql` takes one list of families for two purposes: the place of a cursor and the age of an answer. If requests joined that list, each new question would end every long list with `CURSOR_RESET`. So the statement gets a second list. The cursor keeps the present families. The validator takes both.

| Read | Families added for the validator only |
| --- | --- |
| `Tickets`, and `Triages` with their member rows | `request`, `human_request`, `attachment`, `object`, `relation` |
| `Ticket`, in `ticket_state()` | `request`, `human_request`, `attachment`, `object`, `relation`, `review`, `review_request`, `finding`, `batch`, `policy`, `project` |
| `Relations` | `status` |
| `Review` | `session`, for the new name of the reviewer |

The new kinds start with both lists equal:

| Kind | Families |
| --- | --- |
| `TriageStays`, `TriageBatches`, `BatchDetail` | `triage`, `group`, `task`, `ticket`, `batch`, `status`, `import_receipt`. Batches also `review`, `finding` |
| `TicketRequests` | `request`, `human_request`, `attachment`, `task`, `ticket`, `import_receipt` |
| `TicketHealth` | `task`, `ticket`, `attempt`, `session`, `project` |
| `Submissions`, `SubmissionDetail` | `task`, `ticket`, `manifest`, `attachment`, `object`, `review`, `batch`, `import_receipt` |
| `EarlierFiles` | `task`, `ticket`, `attachment`, `object`, `import_receipt` |
| `TicketSources` | No validator, until T8 has shown which family a run without a submission writes |
| `Note`, `NoteDeliveries` | [No validator](#who-may-read-a-note) |

**2 · The event.** The stream has no new class. `activity/browser.rs` changes for these families:

| Family | Today | New |
| --- | --- | --- |
| `request`, `human_request` | `needs_you` | Also `tickets`, with the ID of its ticket, for a reader with `tickets_read` and `needs_you_read` |
| `attachment`, `attempt`, `review`, `finding` | `tickets` without an ID | With the ID of its ticket |
| `object`, `manifest`, `review_request` | Nothing | `tickets` with the ID of its ticket |
| `relation` | `tickets` without an ID | With the IDs of both tickets |
| `batch` | Nothing | `triages`, and `tickets` with the IDs of its members, up to 50. With more it has no ID |
| `message`, `delivery` of a Triage | Nothing | `history`, by the [rule for notes](#who-may-read-a-note) |

The frame already has a list `tickets`. The present decoder takes up to 50 different IDs in it, and present pages read all of them. So an older page also gets better: it reads one row where it reads the whole list today. Each ID comes from one lookup by primary key in the same statement, for a batch from its members. The line of the statement that lets events of the visibility `owner` through names the same families.

**3 · The page.**

- `tickets` with IDs: it reads these rows again through `ids`, at most 50 in one request, as today.
- **Prerequisites.** A row carries `waits_ids`, the IDs of up to 20 required prerequisites, open or done. When a ticket changes, the page also reads the loaded rows that name it. So a row learns that its prerequisite was finished, reopened, renamed or moved to the Trash, although nothing happened to the row's own ticket. With more than 20, or with one that may not be named, `waits_more` is true, and the row is read again at every change of a ticket in its project.
- `tickets` without an ID: all loaded rows are old. The drawn ones are read at once, in one request, the others when they come near the window.
- **The open ticket has its own list of what it depends on.** It does not come from a row, so it also works when the ticket is filtered out, was opened by a link or lies on a page that is not loaded. It holds the ticket itself, the `waits_ids` in the `summary` of its detail, `waits_for` and `canonical` of its `step`, and the other ticket of every loaded link, in both directions.

| Change | The open ticket |
| --- | --- |
| Names a ticket of this list | The detail with its `step`, and the loaded links, are read again together. That the event does not name the open ticket makes no difference |
| Names another ticket, and `waits_more` is true or not all links are loaded | The same. The list is not complete, so every change of a ticket in the project counts |
| Has no ID, or the first reply is not there yet | The same |
| Has the class `policy`, `projects` or `taxonomy` of its project | The same, because gates, the limit for a quiet holder and names of states come from there |
| Names another ticket, and the list is complete | Nothing |

- These reads use the validators, which already count every change of a ticket in the project. Changes that arrive during a read are taken together into one next read, as today. The place, open parts and typed text stay.
- `live.js` asks the pane with one call, `detail.touches(batch)`, as it asks the rounds today. T0 puts the call in with the present behavior, and T3 writes the list behind it.

**On the Mac** the events of the app name the record and not its ticket. The surface holds this table as its own list of families. For `task` and `ticket` it passes the ID. For `request`, `human_request`, `attachment`, `object`, `relation`, `attempt`, `review`, `review_request`, `finding`, `manifest` and `batch` it sends `tickets` without an ID, at most once in 500 ms. The app's own list treats almost all of these families as changes of the ticket list today (`ProjectionInvalidationRules.entityClasses`), so this is no new kind of load. T2 measures it on the 1,500 tickets. A shared test holds the families of the server, of the page and of the surface equal, and fails for a family that only one of them knows.

*Proof, one test for each family by itself:* the store gets exactly one change, with **no** `task` or `ticket` event beside it. Then, for the list row, the member row of an open Triage and the detail: the old `If-None-Match` gets a 200 with the new value, the event names the right ticket, the page shows the new value without a reload, and a long list keeps its cursor. The same with the change arriving during a running read. *Faults that must fail it:* take one family out of the validator, and send the event without its class.

*Proof for prerequisites.* B waits for A, and B is open. A is finished, and later reopened. Each time the event names **only A**. There is no event of B and none of a link. After the first, B's sentence no longer says that it waits for A, and the link shows A as done. After the second, both are back. The same in each of these cases, with the stream of the browser and with that of the Mac:

| B | A |
| --- | --- |
| Is in the loaded list | Is its only prerequisite |
| Is filtered out of the list, or was opened by a link from another project's list | The same |
| Has 21 required prerequisites | Is the one that `waits_ids` does not name |
| Is still loading when the event arrives | Is its only prerequisite |

*Faults that must fail it:* take the list from the loaded rows, ignore `waits_more`, and read the detail again without its links.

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

The edge answers an unknown name with its own 404, and no log shows it. Change `apps/web/testing/edge.js` and Fleet's `stacks/checklist/web-active.caddy.tmpl` together, in the [Page commit](#order-in-practice) of T0, and **release the edge first**. `SEG` and `Q(…)` have the [meaning of CL-891](shared-ui-design.md#edge-rules).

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
| `/projects/P/tickets/SEG/(requests\|submissions\|sources\|earlier-files)` | `limit`, `cursor` |
| `/projects/P/tickets/SEG/health`, `/projects/P/tickets/SEG/submissions/SEG`, `/projects/P/messages/SEG` | None |
| `/projects/P/messages/SEG/deliveries` | `limit`, `cursor` |

The test copy also refuses `/v1/projects?cursor=…`, which the web client needs once a reader has more than one page of projects. The rule above fixes that. Whether the live template has the same gap must be checked in Fleet.

### Decoders in Rust, rules on the page

`checklist-web-core` gets one exported decoder for each new read, with the rules of [CL-891](shared-ui-design.md#checks-in-checklist-web-core): the reply must name the project and parent that were asked, IDs are unique, lists keep their bounds. An optional field that an older server leaves out is no error. All decoders come with T0.

Three pure rules are modules of the page. They draw or read text and decide nothing that is signed, so they need no Rust, no new crate and no change of `Cargo.lock`.

| Module | Input | Output | Limits, as in the Mac app |
| --- | --- | --- | --- |
| `next-step.js` | `step` | Kind and values of the sentence | |
| `rich-text.js` | Markdown, or the stored blocks of a note | A closed tree: heading, paragraph, quote, list, code, table, chart, file, link, text with bold, italic, strike, code | 32 blocks, 200 rows by 20 columns, 20 series and 1,000 points, 65,536 bytes of HTML and 2,000 elements |
| `test-results.js` | Bytes of a file | Format, counts, failing names, warnings | 4 MiB, 20,000 cases, NUnit XML, TRX, Swift XCTest |

- The page builds nodes from the tree with `createElement` and `textContent`. Markup never reaches the page as markup.
- **XML of a test file** is refused when it contains `<!DOCTYPE` or `<!ENTITY`. Then the engine's own `DOMParser` reads it as `application/xml` into a document that is never shown, and only names, numbers and text are taken out.
- **The browser keeps its rule** that ticket text is never read as HTML, CSS or a link target ([web client](web-client.md#milestone-2--scoped-read-projections-and-web-workspace)). There an HTML block shows its plain fallback, and an address is text with **Copy**.
- The Mac app draws both today, so its shared page does too, by capability. An HTML block becomes a tree with the closed set of elements and styles of `DetailHTMLDocument.swift` and `DetailHTMLStyles.swift`. Anything outside it shows the fallback. A link is drawn only when the host gave its address a [handle](#leaving-the-app), and a press opens the native panel.
- Charts are SVG with the numbers one press away as a table. Four inks (`--accent`, `--change`, `--look`, `--ink-2`) with five line patterns keep 20 series apart. Labels stand at the lines, not only in a legend.
- A text or result file is fetched whole and checked against its listed size and SHA-256, as clips are. Text is shown up to 128 KiB. The gateway sends such files as `application/octet-stream`, so the page decides by name and content, never by type.
- The Swift cases become shared files, `rich-text.json`, `links.json` and `test-results.json` in `apps/macos/Tests/Shared/`. Swift and the page must both pass them until CL-866 removes the Swift side.

## Every function has a place

All 93 rows of the [function map](shared-mac-web-functions.md) in the scope of CL-900. **None is removed.** T0 to T8 are the [tickets](#the-tickets).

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
| 61 | Focus by press and key, Space preview, stable refresh | Row, inspector, [held list](#the-list) | Page, H for Quick Look | Page | T2, T4 |
| 62 | Row menu Open and Copy Key | [Row menu](#the-menu-of-a-row) by a press on **⋯**, by secondary press and by ⇧F10 | H, a native menu | Open, Copy key by the browser's clipboard | T0, T2 |
| 63 | Select, ranges, shown, clear, eligible count | Select, bulk bar | Page | — | T2 |
| 64 | Bulk status, Ready, cancel, reopen | Bulk bar · Status…, with [Mark Ready and Back to Draft](#ready-for-several-tickets) | S | — | T1, T6 |
| 65 | Bulk tags, assignee, Epic, Triage, archive | Bulk bar | S | — | T6 |
| 66 | Skip refused, apply eligible, receipt, Undo | Bulk sheet with **Preview** and **Apply**, strip | S, N | — | T6 |

Selecting has no purpose in a browser, because nothing can be done with a selection there.

### Details

| Row | Function | Shared page | Desktop | Browser | Ticket |
| --- | --- | --- | --- | --- | --- |
| 79 | Ticket detail with close, back, key, title, brief, status, dates, priority | Details pane | Page | Page | T3 |
| 80 | Rich Markdown, raw and styled, code | `rich-text.js`, **Source** under each text | Page | Page | T3 |
| 81 | Edit title, brief, outcome, acceptance, priority, tags with a kept draft | Edit… | S, Q for priority and tags | — | T5 |
| 82 | Status, reason and possible next action | Fact line and next step | Page | Sentence without a button | T3 |
| 83 | Status picker, Ready, back to queue, priority, tags | Press on the fact | Q | — | T5 |
| 84 | Cancel and reopen with reason | Status panel, with a reason field | Q | — | T5 |
| 85 | Planned assignee, eligible workers, reason, old drafts | Press on the assignee | Q, S for a kept draft | — | T5 |
| 86 | Archive and unarchive | ⋯ · Archive… | S | — | T5 |
| 87 | Cleanup impact before archiving | The same sheet, after a press on **Preview** | S | — | T5 |
| **88** | Trash move, restore, single Undo | **Limitation kept.** Trash is for reading. Move and restore had no control in 10A already, and none is added. Undo of a status change and of an archive is in the strip | N | — | T5 |
| **89** | Purge preview | **Limitation kept.** The contract stays dormant and has no control. A removed ticket says "This ticket was permanently removed." | None | None | T3 |
| 90 | Related tickets, canonical duplicate, prerequisites | Links, next step | Page | Page | T3 |
| 91 | Add and remove links, required or order only, search | ⋯ · Links… | S | — | T5 |
| 92 | Ticket note, audience, mentions | Strip | N | Plain note | T4 |
| 93 | Files in a note | Strip · Files | N | — | T4 |
| 94 | Correct and retract an own note | Note · Correct… | S | Shows both texts | T4 |
| 95 | Events and history, separate notes, family history, paging | Notes, with Notes, Events and All. [Families](#the-families-of-the-old-history) in their own parts | Page | Page | T4 |
| 96 | Delivery, queued, picked up, acknowledged | One word on the note, press for the receipts | Page | Page | T4 |
| 97 | Add and update files, managed copy, Open in… | Files · Add…, file · Manage…, Earlier files · Restore link…, Find a file by ID… | S, H | Download, Earlier files as a list | T4 |
| 98 | File facts, missing and cleaned states | Inspector, reason in place, Earlier files | Page | Page | T3, T4 |
| 99 | Markdown and text files, raw and styled | Inspector with Styled and Raw | Page | Page | T3 |
| 100 | Still thumbnails, Quick Look | Thumbnails in Files, Quick Look in the native panel | H | Inspector | T4 |
| 101 | Open owner requests, saved answers | Ticket part · Requests, each opens Needs You at that request, shared or native | H | Opens Needs You | T3 |
| 102 | Triages in the list with counts and groups | The list, with [counts of all members](#counts-of-a-triage) | Page | Page | T1, T2 |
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
| 120 | Exact rich source, tables, charts, embedded files | `rich-text.js`, Source with Copy, file opens the inspector | Page, H | Page. HTML blocks and links as text | T3 |

#### The families of the old history

The frozen app had one list "Work, review & file history" with eleven families. Each has a place now, with all its pages:

| Family | Place |
| --- | --- |
| Files | Files, with cleaned ones in place and unlinked ones under [Earlier files](#files-and-source-runs-that-are-not-on-the-list) |
| Work attempts, Ticket connections | Work · Attempts, Conversations |
| Targets, Source executions | Work · Submissions with their Sources, and All source runs, also those without a submission |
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
| 155 | Measures, test results, playtest bundle | Submission, `test-results.js` | Page | Page | T3, T7 |
| 156 | Source result, reveal in Finder | Submission · Sources, All source runs, Find a source run by ID…, file · Show in Finder | S, H | Facts | T4, T7 |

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

**The app target is full too.** `ChecklistApp` has 4,999 of 5,000 lines. So what joins the parts gets a module of its own, `ChecklistTicketPages`, and `App/` only calls it. T0 first moves `T3Ticket.swift` and `T3TicketActions.swift` unchanged to `ChecklistNativeHandoff`. They have 278 lines and need nothing but `ChecklistTransport`. Of that room T0 uses at most 100 lines.

| Module | Content | Imports, beside Foundation and SwiftUI | Lines, planned | Written by |
| --- | --- | --- | --- | --- |
| `ChecklistTrustedControls`, from CL-863 D | `StripInput`, `StripVisibility`, `DecisionButton`, `StripInk`. New: `CommitButton` | Unchanged | 60 more | T0 |
| `ChecklistSharedWeb`, from CL-863 C | The host and its surface interface | Unchanged | None | |
| `ChecklistTicketIntents`, new | **Values only:** the closed list of requests, the displayed targets, and two small protocols, the sink and the window | None | 250 | T0 |
| `ChecklistSharedTickets`, new | The Tickets surface: reads, field names, `DisplayedTickets`, handles, change families, saved views as values | `ChecklistSharedWeb`, `ChecklistTicketIntents` | 1,200 | T0 |
| `ChecklistTicketPanels`, new | Router, frame of sheets and quick panels, interface of the strip | `ChecklistTicketIntents`, `ChecklistTrustedControls`, `ChecklistStyle` | 450 | T0 |
| `ChecklistTicketPages`, new | Joins surface, router and the four providers, and holds the switch and `TicketWindow` over `WatchModel` | All modules of this table, `ChecklistTransport`, `ChecklistWatchCore` | 250 | T0 |
| `ChecklistNotePanels`, new | Strip, note field, files, hand-out panel, the two lookups | Panels, intents, controls, style, `ChecklistTransport`, `ChecklistOwner`, `ChecklistWatchCore`, `ChecklistEvidence`, `ChecklistDetailFeatures` | 1,100 | T4 |
| `ChecklistEditPanels`, new | Quick panels, edit, links, archive, New Ticket | The same base, `ChecklistTicketActions`, `ChecklistGroups`, `ChecklistCapture` | 1,000 | T5 |
| `ChecklistGroupPanels`, new | Epics, Triages, bulk | The same base, `ChecklistGroups`, `ChecklistListOptions` | 900 | T6 |
| `ChecklistWorkPanels`, new | Work, reviews, findings, conversations | The same base, `ChecklistWorkReview`, `ChecklistNativeHandoff` | 1,100 | T7 |

### The border between page and signature

```swift
// ChecklistTicketIntents: values and two protocols. It imports nothing of ours.
package enum TicketIntent: Equatable, Sendable { /* one case for each kind of the table, with IDs, revision and handle */ }
@MainActor package protocol TicketIntentSink: AnyObject { func receive(_ intent: TicketIntent) }
@MainActor package protocol TicketWindow: AnyObject {      // filters, open records and saved views of the window
    var query: TicketQuery { get }
    var opened: [OpenedRecord] { get }
    func remember(_ query: TicketQuery, opened: [OpenedRecord])
}
// ChecklistTicketPanels: what each of the four panel modules implements.
@MainActor package protocol TicketFormProvider {
    var forms: Set<TicketFormKind> { get }
    func form(for intent: TicketIntent, entry: FormEntry, close: @escaping () -> Void) -> AnyView?
}
```

The module with the web view can build a `TicketIntent` and hand it to the sink. It gets nothing back. The router behind the sink asks the provider that has this form. `ChecklistTicketPages` is the only module that knows both sides: it makes the surface, the router and the four providers, and it gives the `ChecklistClient` to the providers alone. The present `WatchModel` stands behind `TicketWindow`.

A test of imports alone is not enough for this, because Swift can import a module that is only an indirect dependency, and because one exported function could carry a signature across. So four things are checked, and each one fails by itself:

1. **Import list.** Every `import` in `ChecklistSharedTickets` is one of its four modules. `@testable` and `@_exported` are refused there, in `ChecklistTicketIntents` and in `ChecklistSharedWeb`. The four panel modules and `ChecklistTicketPanels` import neither WebKit nor `ChecklistSharedWeb` nor `ChecklistSharedTickets`.
2. **Exported names.** The test takes all `package` and `public` names of `ChecklistTicketIntents` from the symbol graph of the compiler and compares them with a stored list. No type in it holds a closure, a client, a view or `Any`. The only texts in it are IDs, handles, the search and the name of a saved view, and no command takes any of these as a new value. A new name needs a change of that list, and so a review.
3. **No client.** `ChecklistSharedTickets` is made with a reader, a sink and a window, and nothing else. The reader has two functions, one for a listed read and one for the bytes of a listed file. A name such as `ChecklistClient`, `OwnerAction` or `submit` in this module fails the test.
4. **The hostile page.** The [test of opening](#opening-is-not-pressing) sends every intent and counts zero signatures.

*Faults that must fail it:* a function `sign()` added to `ChecklistTicketIntents`, an import of `ChecklistOwner` in the surface, a client handed to the surface by `ChecklistTicketPages`.

`CommitButton` is the button of a sheet that signs, previews or hands out. With `entry: .page` it is a guarded `DecisionButton`. Opened from the native page it is the present button. Each present sheet changes one line for it.

`DetailFeatures`, `Actions`, `Groups`, `ListOptions`, `WorkReview` and `Capture` have between 1,496 and 3,629 lines and keep their forms.

### Server crates

The crates that this work touches are nearly full too. Counted by the rule of the quality guard, which leaves out code for tests only: `checklist-store-project-service` 4,989 of 5,000 lines, `checklist-store-project-access` 4,975, `checklist-store-tickets` 4,969, `checklist-store-identity-access` 4,931. `checklist-store-activity-service` is at the limit. The guard itself decides. Therefore:

| Crate | Content | Written by |
| --- | --- | --- |
| `checklist-store-ticket-browser`, new | Moved out of `checklist-store-project-access` without a change of the text: `rich/tickets.rs`, `rich/tickets/`, `rich/requests/history.rs` and the Triage and Epic parts of `rich/projects.rs`, about 700 lines. Then the [changed reads](#changed-reads), the counts and `step` | T0 moves, then T1 |
| `checklist-store-ticket-records`, new | The [new reads](#new-reads) | T0 creates, then T8 |
| `checklist-store-project-access` | Keeps the way in, the fence and the validators, and calls both, as it calls `checklist-store-media-browser` today | T1 |
| `checklist-store-activity-service`, `checklist-store-tickets` | Room first: long statements move from Rust into `.sql` files without a change of the text. The guard counts Rust lines, and `sql_plans` covers both forms. Then the new families, and `bulk/readiness.rs` | T1 |
| `checklist-store-project-service`, `checklist-store-identity-access` | A few lines each: what the counts need from the list predicate, and the archived projects | T1 |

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

**What that means for tickets.** The native media pages have 4,997 lines. `Tickets/` and `Epics/` have 15,904, which is 3.2 times as much. The same cost for each line would give more than 40,000 new lines, without the parts that are built once. This design needs a little more than half of that, for three reasons:

1. 7,557 of the 15,904 lines are forms, drafts and signed commands. They stay and are opened by the page.
2. The web already has the lists, paging, small updates and five parts of the ticket detail.
3. Host, manifest, tokens, strip rules and place note exist. The host for several projects and the shared controls come with CL-863. No new player and no proof of files is needed.

The sizes below are planning figures from these numbers. They can be wrong by half or double, and each ticket records its real ones. Tests are planned near the measured share of 0.63 lines for each source line.

**The server is the least certain part.** CL-893 needed 6,621 source lines for seven reads, about 950 for each. At that price the eleven new reads alone would need more than 10,000. T8 plans about 270 for each, because none of them holds files, frames or drafts, and records, routes and decoders are in T0. A crate has room for 5,000 lines, and eleven reads of 455 lines would already be more. So the limit of the crate decides, not only the size of the ticket. When the first three reads of T8 need more than 400 lines each, or the crate passes 4,000, T8 is cut in two at once:

| | Reads | Crate and tests |
| --- | --- | --- |
| T8 | Stays, batches, submissions, source runs, earlier files, seven reads | `checklist-store-ticket-records`, as before |
| A new ticket | Requests, health, notes and deliveries, four reads | `checklist-store-ticket-notes` and `browser_ticket_notes/`. The name is reserved here. The present [holder of the manifests](#one-order-for-the-manifests) makes both in one commit, only when they are needed |

`checklist-store-ticket-records` stays the one way in for all eleven kinds and passes four of them on. T8 alone owns that dispatch, so `rich.rs` of T1 does not change.

## The tickets

Nine tickets under CL-864: one that lays the ground, and eight that then run beside each other. T0 fixes every shared file and the whole contract, with recorded example replies. After it, T1 to T8 do not wait for each other.

```text
CL-863 A to D ─▶ T0 ─┬─▶ T1 lists, groups, freshness ─┐
                     ├─▶ T8 new detail reads          │
                     ├─▶ T2 lists on the page         │
                     ├─▶ T3 details on the page       ├─▶ CL-864: join, whole check
                     ├─▶ T4 notes, files, strip       │   by an independent agent
                     ├─▶ T5 daily changes             │
                     ├─▶ T6 Epics, Triages, bulk      │
                     └─▶ T7 work and reviews ─────────┘
```

| | Title | Rows | Source | Tests |
| --- | --- | --- | --- | --- |
| T0 | Lay the shared ground for ticket pages: contract, Tickets surface, module borders and one switch each | 18, 25, 26, 28, 29, 62 | 3,000 | 1,900 |
| T1 | Let ticket lists, groups and details say everything they need, always fresh, and set many tickets Ready | 54, 64, 102, 119, and data for 52, 82, 90, 95, 98, 103, 106, 110 to 112, 139, 149 | 3,000 | 2,100 |
| T2 | Show ticket lists with filters, saved views, Trash and Triages on one shared page | 15 to 17, 23, 27, 45, 52 to 63, 102, 103, 119 | 2,300 | 1,500 |
| T3 | Read a ticket on one shared page: text, tables, charts, test results and files | 24, 79, 80, 82, 89, 90, 98, 99, 101, 117, 120, 155 | 2,600 | 1,700 |
| T4 | Write notes and open files from the shared ticket page | 61 (Quick Look), 92 to 98, 100, 106, 156 | 2,300 | 1,500 |
| T5 | Change a ticket in two presses, and create one, from the shared page | 31 to 36, 81, 83 to 88, 91, 118 | 2,100 | 1,400 |
| T6 | Run Epics, Triages and bulk changes from shared pages | 64 to 66, 104 to 116 | 2,700 | 1,700 |
| T7 | Do the owner's own work, reviews and handoffs from the shared page | 139 to 156 | 2,500 | 1,600 |
| T8 | Let the web and the Mac read notes, deliveries, submissions, source runs, batches and health of a ticket | Data for 80, 94, 96, 97, 101, 104, 105, 140, 144, 148, 155, 156 | 3,000 | 2,200 |
| | **Together** | | **23,500** | **15,600** |

### Who owns which files

**Each path has exactly one writer at a time, and nobody else changes it.** New files are marked with +. Page files are flat in `apps/web/`, as the manifest requires, with at most 270 code lines each. The manifest lists new files by itself. A script checks that no path of this table lies in a path of another line.

| | Web, in `apps/web/` | Mac, in `apps/macos/` | Server, in `server/` |
| --- | --- | --- | --- |
| T0 | `index.html`, `style.css`, `tokens.css`, `glyphs.js`, `dom.js`, `popover.js`, `layout.js`, `navigation.js`, `routes.js`, `app.js`, `list-page.js`, `project-view.js`, `live.js`, `live-frontier.js`, `events.js`, `media-host.js`, +`ticket-routes.js`, +`ticket-intents.js`, +`detail-segments.js`, `testing/edge.js`, +`testing/ticket-server.js` | `Package.swift`, `scripts/affected_checks.py`, `Sources/ChecklistTrustedControls/`, +`Sources/ChecklistTicketIntents/`, +`Sources/ChecklistSharedTickets/`, +`Sources/ChecklistTicketPanels/`, +`Sources/ChecklistTicketPages/`, `Sources/ChecklistApp/App/`, `Sources/ChecklistApp/Tickets/Model/`, +`Tests/ChecklistSharedTicketsTests/`, +`Tests/ChecklistTicketPanelsTests/`, +`Tests/Shared/links.json`, +`Tests/Shared/next-step.json`, +`Tests/Shared/change-families.json` | `Cargo.toml`, `Cargo.lock`, `sql/`, `.sqlx/`, `crates/checklist-wire/`, `crates/checklist-api-identity/`, `crates/checklist-api-registry/`, `crates/checklist-web-core/`, `crates/checklist-difftest/Cargo.toml`, +`crates/checklist-store-core/src/visible_note.sql` |
| T1 | None | None | +`crates/checklist-store-ticket-browser/`, `crates/checklist-store-project-access/`, `crates/checklist-store-project-service/src/projects/ticket_page/`, `crates/checklist-store-identity-access/src/browser/`, `crates/checklist-store-activity-service/src/activity/`, `crates/checklist-store-tickets/`, `crates/checklist-domain/src/tickets/`, `crates/checklist-api-catalog/`, +`crates/checklist-difftest/tests/browser_tickets/` |
| T2 | `tickets-view.js`, `ticket-groups.js`, `filters-view.js`, `main-pane.js`, `loader.js`, `cache.js`, +`ticket-row.js`, +`row-heights.js`, +`ticket-filter.js`, +`ticket-views.js`, +`ticket-select.js`, +`past-triages.js`, +`rail.js`, +`lists.css` | None | None |
| T3 | `detail-pane.js`, `detail-view.js`, `media-view.js`, `inspector-model.js`, +`detail-ticket.js`, +`detail-links.js`, +`next-step.js`, +`rich-text.js`, +`rich-draw.js`, +`rich-chart.js`, +`test-results.js`, +`detail.css`, +`rich.css` | +`Tests/ChecklistRichTextTests/`, +`Tests/Shared/rich-text.json`, +`Tests/Shared/test-results.json` | None |
| T4 | `write-view.js`, `detail-actions.js`, +`detail-notes.js`, +`note-card.js`, +`note-delivery.js`, +`detail-files.js`, +`notes.css` | +`Sources/ChecklistNotePanels/`, `Sources/ChecklistApp/Tickets/DetailFeatures/`, `Sources/ChecklistApp/Evidence/`, +`Tests/ChecklistNotePanelsTests/`, +`Tests/Shared/note-cases.json` | None |
| T5 | +`detail-edit.js`, +`edit.css` | +`Sources/ChecklistEditPanels/`, `Sources/ChecklistApp/Tickets/Actions/`, `Sources/ChecklistApp/Capture/`, +`Tests/ChecklistEditPanelsTests/`, +`Tests/Shared/edit-cases.json` | None |
| T6 | +`epics-view.js`, +`epic-detail.js`, +`triage-detail.js`, +`batch-view.js`, +`bulk-bar.js`, +`groups.css` | +`Sources/ChecklistGroupPanels/`, `Sources/ChecklistApp/Tickets/Groups/`, `Sources/ChecklistApp/Tickets/ListOptions/`, `Tests/ChecklistListOptionsTests/`, +`Tests/ChecklistGroupPanelsTests/`, +`Tests/Shared/group-cases.json` | None |
| T7 | +`detail-work.js`, +`attempts-view.js`, +`submission-view.js`, +`review-view.js`, +`conversations-view.js`, +`work.css` | +`Sources/ChecklistWorkPanels/`, `Sources/ChecklistApp/Tickets/WorkReview/`, `Sources/ChecklistApp/NativeHandoff/`, `Tests/ChecklistNativeHandoffTests/`, +`Tests/ChecklistWorkPanelsTests/`, +`Tests/Shared/work-cases.json` | None |
| T8 | None | None | +`crates/checklist-store-ticket-records/`, +`crates/checklist-difftest/tests/browser_ticket_records/` |
| Join | None | `Bundle/WebApp.sha256` | None |

- **One Swift module, one writer.** The present native pages in `ChecklistApp/Tickets/`, `Epics/` and `Agents/` outside these folders are changed by nobody. The panel for the primary Epic is in T5 and uses `GroupTicket`, `GroupGateway`, `GroupMutationState` and `PreparedMembership` of `ChecklistGroups`. They are internal today. T0 makes these four `package`, and T6 keeps their names and meaning.
- **Documents have two writers, and no worker is one.** T0 writes [architecture.md](architecture.md) in its [turn](#one-order-for-the-manifests), because the quality guard reads the crate map there and wants it in the commit of the new crates. The join writes [ui.md](ui.md), [web-client.md](web-client.md), [api.md](api.md), [mcp-contract.md](../mcp-contract.md) and this page. The join is the role of whoever leads CL-864, from the first commit of T0 to the release. T0 to T8 put their text for these five into the hand-in as one file each. The join merges it in the same round, so no code goes out without its documents. A worker who finds an error in this contract says so in the hand-in.
- **Generated files have one writer.** `sql/` and `.sqlx/` come from the statements of all crates together. T1 and T8 test theirs with a catalog overlay and hand in the list. T0 refreshes the catalog, in one turn for each landing. `WebApp.sha256` is written by the join, once for each round. Nobody edits `quality/` to pass.
- **The edge.** T0 changes `testing/edge.js`, `edge.test.js` and, in Fleet, `stacks/checklist/web-active.caddy.tmpl`, from the one [table above](#edge-rules), all in its Page commit. They belong with `routes.js`, because `edge.test.js` fails for a route of the page without its rule.
- **Example replies** lie in `crates/checklist-web-core/tests/ticket-replies/`, a folder of T0 in `server/`. The decoders test against them there, and `testing/ticket-server.js` reads the same files. So the Contract commit writes nothing in `apps/web/`.
- **Tests.** New cases go into the new files and targets of a ticket. On the web, `cache.test.js`, `facets.test.js`, `facets-races.test.js`, `large-board.test.js`, `long-lists.test.js` and `pagination.test.js` belong to T2, `write.test.js` and `messaging.test.js` to T4, and `core.test.js`, `edge.test.js`, `events.test.js`, `session.test.js` and `workspace.test.js` to T0. `ChecklistWatchTests` and all other present tests stay as they are and must pass.
- A ticket that needs a change in a foreign file asks its owner for it in a note. It does not edit the file.

### From T0 to the others

T0 works in folders that belong to others later. It does so before they start, and never after.

**No worker from T1 to T8 ever writes these:**

- **What stays with T0 to the release:** `crates/checklist-difftest/Cargo.toml` with its two entries `[[test]]`, `sql/`, `.sqlx/`, and the whole contract: records, kinds, paths, rights in `capability()`, decoders, example replies and `visible_note.sql`. With Contract it is complete and tested, and every `match` over the kinds compiles.
- **The five manifests:** `Cargo.toml`, `Cargo.lock`, `architecture.md`, `Package.swift` and `scripts/affected_checks.py`. T0 holds them in its turn of [one order for all three plans](#one-order-for-the-manifests), and that turn ends with its Mac commit.

| T0 hands over | To | With | State at the handover |
| --- | --- | --- | --- |
| `crates/checklist-store-ticket-browser/` with the moved statements | T1 | Contract | A pure move. The history of a ticket already includes the shared rule for notes. All present replies are byte for byte the same, and the plan catalog changes only in its places |
| `crates/checklist-store-project-access/`, where one line in `src/browser/rich.rs` now sends the new kinds on, and the families of the new kinds stand in the page fence | T1 | Contract | Works |
| `crates/checklist-difftest/tests/browser_tickets/`, with its main file and one first case | T1 | Contract | Runs and passes |
| `crates/checklist-store-ticket-records/` with one arm for each new kind | T8 | Contract | Each arm answers `InvalidInput`, so the path gives 400, as an unknown kind does today. T8 replaces one arm after the other, and every step compiles |
| `crates/checklist-difftest/tests/browser_ticket_records/`, with its main file and one first case | T8 | Contract | Runs and passes |
| The new page files, each with its present content or an empty part, linked and listed | T2 to T7, each its own line of the table above | Page | The page looks and works as before |
| One provider file in each of the four panel modules, with its folder for tests | T4 to T7, one module each | Mac | Returns no form. The router then says "Open this in the native page" |
| `Tests/ChecklistRichTextTests/` with one first case | T3 | Mac | Runs and passes |
| `T3Ticket.swift` and `T3TicketActions.swift` in `Sources/ChecklistApp/NativeHandoff/` | T7 | Mac | A pure move. The native page calls them as before |
| `package` on the types that a panel module needs, in `DetailFeatures`, `Actions`, `Groups`, `ListOptions`, `WorkReview`, `NativeHandoff` and `Capture` | T4 to T7, each its own folders | Mac | Only the word `package`. No behavior changes |

**Who writes at each stage.** A stage ends with a reviewed commit on `main`. Only then does the next writer of a path start.

| Stage | `server/` | `apps/web/` | `apps/macos/` |
| --- | --- | --- | --- |
| Before | CL-863 A, CL-744 | CL-863 B | CL-863 C and D |
| **Contract** | T0 alone | CL-863 B may still work. T0 writes nothing | CL-863 C and D may still work. T0 writes only its two new files `next-step.json` and `change-families.json` in `Tests/Shared/` |
| **Page** | T1 and T8 in their folders. T0 in what stays with it | T0 alone, after CL-863 B | The same. T0 adds only `links.json` in `Tests/Shared/` |
| **Mac** | The same | T2 and T3 in their files. T0 in its line. The files of T4 to T7 wait | T0 alone, after CL-863 C and D. T3 adds only its two case files in `Tests/Shared/` |
| **Work** | T1 and T8 in their folders. T0 for the catalog. CL-863 E in the manifests and in its own files | T2 to T7 in their files. T0 in its line | T3 to T7 in their folders. T0 in its line, without the manifests. CL-863 E in the manifests and in its own files |
| **Join** | T0 for the catalog, then nobody | Nobody | `WebApp.sha256` |

1. T0 has three commits: contract, page, Mac. Each one builds, passes all present tests, is reviewed by itself and lies on `main`.
2. With the commit T0 sends one note to the workers it frees: the commit, the paths that it hands over, and the example replies.
3. From then on T0 does not write in the paths that it handed over. The worker claims them as its file scope, and Checklist refuses a second writer.
4. A new dependency between crates or modules changes `Cargo.lock` and the crate map, or `Package.swift`. T0 puts in all that this page names. For a later one the worker sends a note to the present [holder of the manifests](#one-order-for-the-manifests) and does not edit the file.

### What each ticket must prove

| | Proof beside the common limits |
| --- | --- |
| T0 | Media review and Needs You are unchanged: all their web and Mac tests pass, and their pages are the same picture for picture. With all switches on Native there is no web process. Hostile requests are refused: unknown kind, extra field, foreign ticket, old revision, wrong frame, unknown handle. The [test of opening](#opening-is-not-pressing) counts zero, and the [four checks of the border](#the-border-between-page-and-signature) each fail for their fault. Between two commits of T0, `main` builds and runs with an old page and with an old app. `ChecklistApp` stays under its limit after each commit. If CL-863 A has not done it, the route test in `routes.rs` is repaired: it still expects 20 paths where CL-893 made 27, and its sample does not replace `{i}` |
| T1 | Browser and owner web return the same JSON. Without `more=1` the two replies that Media review reads are byte for byte the same. The [counts](#counts-of-a-triage) and every case of [`step`](#the-step-record). [Each family by itself](#what-makes-an-answer-old) makes row, member row and detail new, and no long list loses its cursor. The five tickets of [Ready for several](#ready-for-several-tickets). A second project, a missing right and a revoked grant reach no reply and no 304. A ticket in the Trash answers in the Trash list and with its basic detail, and each of its protected sections, files and notes stays closed, also for a 304. Fixed statement counts, `sql_plans` without a new exception. Archived projects can be read, and cannot be written or streamed |
| T2 | First pictures of five main states in light and dark, with a UI review before the rest. The 1,500 tickets of CL-695. The [table of heights, touch and focus](#accessibility) in both engines and with VoiceOver. Each filter against the native list with the same answer: the same tickets in the same order. Old saved views appear. The browser stores no search text |
| T3 | First pictures of a ticket, a Draft, a blocked one, a done one and a canceled one, with a UI review before the rest. Shared cases for text, links and test results in Swift and on the page, with one wrong rule that must fail. `next-step.json` with every unknown input, and the [four request counts](#the-step-record) on one Draft. The open ticket follows its [prerequisites](#what-makes-an-answer-old) when only they are named. Hostile text: markup, scripts, `javascript:` links, an address without a handle, bidirectional marks, entities, 2,001 elements. No digest or ID outside Details, checked by a test over all example replies |
| T4 | A changed receiver stops the note. A lost answer leads to one note. The draft survives a reload, a drop and a restart. A dropped file shows the page nothing. The browser can send a plain note and nothing else. [A valid handle launches nothing](#leaving-the-app) without a native press. A stale restore is refused, and both lookups find what the lists show |
| T5 | Every change with a held answer and a second press. The panel refuses presses at 399 ms and in a double click. A change of the ticket behind an open panel refuses. Cancel and reopen need their reason. The archive sheet makes no preview by itself from a page, and still makes one from the native page |
| T6 | 200 tickets, some refused, previewed, applied, undone. Opening, choosing a kind and reloading sign nothing. Ready and Back to Draft with their Undo. A Triage member that leaves between preview and apply. One status for all members, or for none. Epic progress equals the native number |
| T7 | A claim credential never reaches the page, checked with marked values in every reply and log. No control for a verdict or a ticket's own requirements exists. **Start in T3** and **Open in T3** stay hidden. A finished conversation is claimed as stopped only on proof |
| T8 | Every record of the [rule for notes](#who-may-read-a-note) by ID, with and without `If-None-Match`: one and the same 404, no 304, no event. No byte of an unlinked file. A run without a submission. A private field in a stored record appears in no reply. Without `agents_read` no new name leaves the server. Fixed statement counts for the largest submission |

CL-864 itself then checks the whole: every row used by a reviewer who did not build it, the [limits](#limits-to-meet) against the native pages, keyboard and VoiceOver, and light and dark pictures of both versions. As for CL-862, an independent agent makes this comparison and records Go or Change first. The owner can look at any time and is not waited for.

### Order in practice

- **After CL-863 A to D, because of files.** By its [table of writers](shared-needs-you.md#who-changes-which-file), A has `server/` and the edge template, B `apps/web/`, C `Package.swift`, `ChecklistSharedWeb/` and `App/`, and D the trusted controls and `Evidence/`. T0 starts each commit when **all** of the named work is on `main`:

| Commit of T0 | Starts after | Then can start |
| --- | --- | --- |
| **Contract:** records, kinds, rights and families, decoders, example replies, both crates, both test folders | CL-863 A, and CL-744, which also changes `Cargo.toml`, `Cargo.lock` and the crate map | T1, T8 |
| **Page:** places, registry, `routes.js` together with `testing/edge.js`, `edge.test.js` and the edge template in Fleet, test server | Contract, and CL-863 B | T2, T3 |
| **Mac:** intents, surface, panels, switches, menu | Page, and CL-863 C and D | T4, T5, T6, T7 |

- **CL-862 runs beside this work.** If its evaluator records "Change first", the points become tickets of the plan. They change T0 to T8 only where they name something that these tickets share.
- **CL-865 follows in the files that both need.** Its foundation ticket F writes the server manifests, routes, decoders and crate map, the web registry and `main-pane.js`, `Package.swift` and `App/`. As its [design](shared-workspace-pages.md#f--prepare-the-reads-modules-and-switches) says, F starts each part after the last overlapping commit: for the manifests that is CL-863 E, and here T0 and T1 on the server, T0 and T2 on the page, T0 and T7 on the Mac. T3 writes nothing in `checklist-web-core`, so F need not wait for it there.
- **Files allow eight workers at once. Build places do not.** T1 and T8 share the one warm server tree, and T4 to T7 the one warm Mac tree. T2 and T3 need neither. So run T1, T2, T3 and T5 first, then T8, T4, T6 and T7. Web tests run while the others build.
- T2 to T7 work against the example replies of T0 until T1 and T8 are in. The first combined round runs all of them against the real server chain.
- Release: edge rules, then server, then web, then the Mac app. New pages with an older server show what that server sends.
- Each ticket can ship alone behind the switch. The switch stays on Native until the evaluation of the whole page says Go.

### One order for the manifests

Five files are needed by all three plans. They have one holder at a time, and the turn passes in this order only:

```text
CL-744 ─▶ CL-863 A, C, D ─▶ CL-864 T0 ─▶ CL-863 E ─▶ CL-865 F
```

| File | Turns, one after the other |
| --- | --- |
| `Cargo.toml`, `Cargo.lock`, `architecture.md` | CL-744 → CL-863 A → CL-864 T0 → CL-863 E → CL-865 F |
| `Package.swift`, `scripts/affected_checks.py` | CL-863 D → CL-863 C → CL-864 T0 → CL-863 E → CL-865 F |

- A turn ends with a reviewed commit on `main`. The next holder starts from that commit.
- **The turn of T0** begins with Contract for the first three files and with Mac for the other two. For all five it ends with the Mac commit, which frees T4 to T7 and lets E begin.
- **E works beside T1 to T8 and meets none of them.** They hold no manifest, and E's other files stand in none of the [lines above](#who-owns-which-files).
- **A late line,** such as a dependency that nobody foresaw or the second crate of T8, is written by the holder of that moment from a note: T0 until its Mac commit, then E until F starts. When E is already done, the orchestrator adds the line in the combined round, before F starts.
- F comes last. It also waits for T1 to T8 wherever it shares one of their files.

## Open points

| Point | Why it is open | Default |
| --- | --- | --- |
| Archived projects in the browser | It widens what the reader may read, within the owner's direction of 13 December ("the same things as the Mac app") | Reading only, with its own review |
| One press to send a note to the shown receivers | The Mac app asks once more today | One press for the usual receivers, confirmation for everything else. The audit of T4 decides |
| Quick panels in place of sheets | New native controls. The audit of T5 must try them with a hostile page, as in CL-861 | On. If it fails, the page opens the present sheets |
| `⌥⌘↑/↓` in a browser | Whether browsers use it was not tested | Not taken. `↑` and `↓` do the same |
| Row heights and pane widths | No prototype was drawn. The [table of heights](#the-list) is computed from line heights | Measured in T2 and T3. A height is never a rule |
| A second press to open a link or Quick Look | The page cannot prove a press. A direct way would need a native control over the page at the place of the link | Two presses. T4 may propose the direct way with its own security review |
| Size of T8 | One comparison, CL-893, says it could be more than three times as much | Cut in two after three reads, with a second crate, as [described](#what-the-first-page-has-cost) |
| Links and HTML blocks in a browser | The present contract forbids both. Opening them would need a change of that contract with its own security review | Text only, as today |
| Windows | No host and no audit | Reading only |
