# Shared Needs You

The design of the Needs You page that the web, Mac and Windows share, what it reads, how the Mac app answers from it, and how the work is cut into tickets.

| | |
| --- | --- |
| Ticket | CL-899 "Design shared Needs You UI, host/read contract, and parallel ticket split (CL-863)", in CL-T170 "Pass 42 · One shared version for web and Mac" |
| Builds on | [Architecture and security rules](shared-mac-web.md) (CL-857), [design system](shared-ui-design.md) (CL-891), [function list](shared-mac-web-functions.md), and the decision strip of CL-861. Where this page differs from CL-857, CL-857 wins |
| Used by | CL-863 "Answer requests, approvals and reviews on a shared Needs You page on the Mac" and its [five tickets](#the-work-in-five-tickets). [Tickets](shared-tickets-design.md) (CL-864) and the [workspace pages](shared-workspace-pages.md) (CL-865) use its [host](#several-pages-several-projects) |
| Basis | Source at commit `5ca62b89`, read on 26 December 2026, and line counts at `90dc6a31`. Statements about present behavior come from the source. Nothing was run against the installed app or the live service |
| Status | A design. It changes no product code, removes no function and authorizes no release |
| Start | CL-863 runs in parallel in CL-T170 and no longer waits for CL-862. The owner said on 26 December 2026: "I already told you I want you evaluating it" and "you verify them and handle them not me". So an independent agent makes the comparison of CL-862, as its acceptance now says, and the owner is not asked to verify |

Owner, 25 December 2026: "make sure the design is minimal, but beautiful, and minimizes clicks and is easy to use."
Owner, 6 December 2026: "I did want an improved more minimal look but I still wanted the old features. Never asked for any to be removed from the app."

## The design in seven decisions

1. **The question is the page.** What the agent wants, the file, the answer. Everything else is one quiet line or one press away.
2. **A simple question takes one press.** With one question and a few choices, the choices are the buttons of the strip. Today the same answer takes three presses.
3. **One strip answers, and it shows all that it sends.** The native strip names the question, the project, every answer, every file and every note in its own text. The page never sends, signs or counts a file as seen.
4. **The app owns the words.** Each change goes to the app in the same moment that it is typed. The page holds nothing back.
5. **Looking is one press, and it must be real.** The app gives credit when it has drawn the verified file in front of the owner for a second, not when it was asked to open it.
6. **Each thing once.** A text stands once where it is read. Only what a press will send stands a second time, on the strip. No ID, digest, revision or form number is visible. **Verification info** has them.
7. **No new right.** The browser keeps its four commands. Two present replies get more fields, and three small paged reads carry what has no upper limit.

## What the source shows

These facts shape the design. Some are defects of today that the tickets below repair.

| # | Fact | Where | Consequence |
| --- | --- | --- | --- |
| 1 | **An alert cannot open its request.** The app asks the inbox for one item by `owner_inbox_id` with the kind `request` or `review`. The server accepts that name only for `approval` and answers 400 to the others. The app then says "This Needs You item is unavailable." The app's test uses a fake server that accepts it | [inbox_query.rs](../../server/crates/checklist-store-owner/src/inbox_query.rs) `view`, `OwnerInboxView.followLink`, `OwnerRestoreTests` | Links open through the request read, never through the inbox |
| 2 | **An alert of a review forgets its request.** It keeps the ID of the review. The inbox joins a review to its request only while the review is `human_pending` on the current manifest, so an answered review cannot be found again | `DesktopAlertReads.request`, `workspace.sql` | An alert keeps [both IDs](#alerts-badge-and-links) from the start |
| 3 | **No server record makes a key approval row.** The one exact approval read always answers 404, because "No trusted pending key/grant request producer exists". Enrollment uses the approval commands | `owner_inbox/mod.rs` `workspace` | The native approval sheet stays and keeps its place in the list. The shared page draws no approval |
| 4 | **The browser shows "No value" for an approval or a check.** The reply leaves out `result`, the explanation, the kind of response, and a custom answer when a text stands beside it | [forms.rs](../../server/crates/checklist-store-project-access/src/browser/rich/requests/forms.rs) `answers_text`, `inbox-view.js` `valueText` | The [read contract](#read-contract) adds them |
| 5 | **A question back also sends what is already filled in.** `clarification` and `cannot_do` carry the answers and files of the draft. The present dialog does not say so | `RequestAction.swift` `addResponse` | The strip lists them before every send |
| 6 | **A file counts as seen when its address is set.** `OwnerInspectionView` calls `opened` as soon as it assigns the URL, before anything is drawn | `OwnerInspectionView.swift` | Credit needs a [witness](#a-look-that-counts) |
| 7 | **An owner review names its manifest but not its files.** Only the one attached target of a request can earn inspection credit. The server accepts exactly that file or none | [request_detail.rs](../../server/crates/checklist-store-owner/src/request_detail.rs) `review_target`, `validate_review_answer` | The page lists the submitted files and never says that they were checked |
| 8 | **Earlier files have two sources, each cut at 50**: earlier forms of the request, and earlier submissions of the review. The app joins them and says nothing about the rest | `retained_inspection.rs` `prior_request`, `prior_review` | Two lists, each paged to its end |
| 9 | **The browser refuses every command on a protected request**, also Snooze and Cancel. Protected means a target file, a target manifest or a review. The reply says so only through `target`, which is empty when the stored file has changed | `browser/owner/scope.rs` `check_request`, `requests.rs` `detail` | A field of its own says `protected` |
| 10 | **The embedded page belongs to one project.** Scope, event stream and file checks each hold one project ID. Needs You covers all projects | `DesktopProject`, `DesktopStream`, `DisplayedFiles` in `ChecklistSharedWeb` | The host needs a scope of several projects before the page can open |
| 11 | **The Mac page refuses a reply with an unknown field name** and goes back to Native with "Access to this project changed." | `DesktopProjection.allowed` | New fields never enter a reply that an earlier Media review page reads. See [compatibility](#compatibility) |
| 12 | **The native search reads whole records.** It matches the raw JSON of the questions, with the folder of a check in it, and notes without the visibility rule of the browser history | [request_search.sql](../../server/crates/checklist-store-owner-service/src/owner_inbox/request_search.sql) | The shared page gets a search of its own, over named fields only |
| 13 | **The draft store can be full.** All drafts and commands of an installation share 512 KiB, 32 drafts and 16 unsettled commands. Drafts are stored as base64, so about 393,000 bytes of text fit. One legal form with 30 answers of 16,000 bytes does not | `OwnerCommandJournal.swift` `save` | [A full store](#when-the-draft-store-is-full) loses no text |
| 14 | **Nobody can sign a local file reference.** The server accepts `attachment_reference_save` with a machine proof. No client makes that proof, and the present form offers only an uploaded copy | `workspace_files/proof.rs`, `RequestFileQuestion.answer` | Row 134 is [ticket E](#e--files-that-stay-on-the-mac) |
| 15 | **The two lists use different rules.** The browser list leaves out four legacy kinds of request that the native list keeps. No current writer was found for those kinds | `requests.rs` `VISIBLE_REQUEST`, `workspace.sql` | For the owner, page, sidebar and Dock must use one rule |
| 16 | **The strip ignores the text size of the app.** Its buttons draw 13 and 14 points and cut long labels | `DecisionButton.draw` | Labels follow the text size and wrap |
| 17 | **The build has no room.** `ChecklistOwner` and `ChecklistTransport` have 5,000 of 5,000 lines, `ChecklistApp` 4,999, `ChecklistMedia` 4,997, and two test targets are full too | [Limits](../agents/code-quality-limits.md) | A move comes first. See [modules](#modules-on-the-mac) |

## The page

### Layout

Tokens, type, spacing, building blocks and the three layouts come from the [design system](shared-ui-design.md#design-tokens). This page adds no color, size or duration.

| Layout | Container | Panes |
| --- | --- | --- |
| Spacious | 73.3rem and wider | List 22rem · request |
| Compact | 48 to 73.3rem | List 18rem · request |
| Narrow | Under 48rem | One pane. The list, then the request with **Back** |

The text of a request is at most 44rem wide. On the desktop the strip runs under both panes.

```text
 Needs You    [ Requests 2 | Your tickets 3 ]                          Shared | Native
 [ Search ]   Open  Snoozed 1  Answered  All     All projects ▾
┌───────────────────────────────┬──────────────────────────────────────────────────────┐
│▌Which release date?           │ Painter, in Release checklist ›                      │
│▌Example · EX-21 · 10 min      │                                                      │
│▌◆ Blocks work                 │ Both days fit the plan. The later one leaves two     │
│                               │ more days for tests.                                 │
│ Approve the new start page    │                                                      │
│ Example · EX-18 · 2 h         │ Earlier answers  1  ›                                │
│                               │                                                      │
├───────────────────────────────┴──────────────────────────────────────────────────────┤
│ Which release date?                                              Example · EX-21   ⋯  │
│ [ 1 “Monday 4 January” ]  [ 2 “Friday 8 January” ]                                    │
│ Add a note   Ask a question…   Snooze                                                 │
└──────────────────────────────────────────────────────────────────────────────────────┘
```

### Say each thing once

| Text | Stands | And a second time |
| --- | --- | --- |
| Title | In the row of the list. The request pane has it as its heading only when the list is not beside it, or when the row had to cut it | On the strip, because it is part of what is signed. In a browser it is the heading above the form instead |
| Project and ticket key | In the row | On the strip |
| Blocks work, age | In the row. In the narrow layout in the first line of the request | Never |
| Requester, ticket title | In the first line of the request | Never |
| Explanation, check, files | In the request | A file that is sent or that was looked at has its name on the strip |
| Question and options | Short form on the desktop: on the strip only. Else in the page | The [statement](#the-statement) of a long form, only at the moment of sending |

So a title is visible at most twice: once to find it and once to answer it. A test counts the visible texts of each state and fails on a third title or on any other text that stands twice outside this table. What the eye does not get twice, [VoiceOver still hears](#accessibility).

### The list

- **Requests** and **Your tickets** are two segments with their counts. The count of Requests is the number of open requests, also while the list shows another filter.
- A row has the title in at most two lines, then project, ticket key and age. An open row has no "Open" badge, because the filter says it.
- **Blocks work** is a filled diamond with the words, in `--change`. **Draft** in `--ink-2` marks a row with saved text that was not sent. Only the desktop knows drafts.
- The order is newest first, as in the browser today. The native list sorts by project and ID, which says nothing to a reader.
- A heading such as **Reviews** appears only when the page shows more than one kind.
- [Search](#search) covers titles, explanations, questions, options, notes and saved answers.
- More rows load on scrolling, 50 at a time.
- **Answered** ends with one quiet line on the desktop when this Mac has them: **Media decisions saved on this Mac…** It opens the present native list. Nothing else about media appears here.

**Your tickets** shows key, title and state of each open ticket that is assigned to the owner. A press opens the ticket: in the page in a browser, on the Mac in the version that its own switch selects.

### One request

From top to bottom. An empty part leaves no heading and no gap.

| Part | Content |
| --- | --- |
| Heading | The title, only by the rule above. For a screen reader the pane is always named by it |
| First line | Requester and ticket title. The ticket title is a link. In a browser also the project |
| State | Only when the filter does not say it: Snoozed, Answered with its date, Canceled |
| Explanation | Text of the agent, as paragraphs. At most 65 characters in a line |
| Check | "Run this check": command, expected result, reason. In a browser with **Copy command**. On the desktop that button and the folder stand on the strip, see [paths](#paths-stay-native) |
| File | The [exact file](#files) and its earlier versions |
| Submitted files | For a review: "Submitted files 12 ›". Opened, it lists them and says "Your answer counts for the review as a whole. These files are for reading." |
| Form | Only for a [long form](#short-and-long-forms), and always in a browser |
| Earlier answers | [Folded](#earlier-answers) while the request is open. Open when it is answered |

### Short and long forms

A form is **short** when it has exactly one question, no requested file, and one of these:

- an approval or a check, or
- one choice with 1 to 8 options, each at most 60 characters, or
- a text answer.

Everything else is **long**: several questions, several choices, long option texts, or a requested file.

| | Short, desktop | Long, desktop | Browser, both |
| --- | --- | --- | --- |
| Where the owner answers | Strip only. No answer text comes from the web view | Fields in the page. Each change goes to the app's draft | Fields in the page |
| What sends | The option itself. **Send answer** for a text | The strip, below the [statement](#the-statement) | **Send answer** under the form |
| Presses for one choice | 1, or 2 when the options [do not fit](#two-heights) | | 2, as today |

A choice that allows an own answer gets one more button, **Other answer…** It opens a field "Your own answer", and its own button sends the text.

Requests offer no Withdraw, because the service has none for an answer. So the browser keeps its two presses. On the desktop the [settle time](shared-ui-design.md#safe-speed) and the fresh press protect the single one, as they do for a take.

**A long form in the page.** Each question is a `fieldset` with its prompt. "Optional" stands beside an optional one, and nothing marks the usual required one. Choices are full-width rows of at least 24 px height, 44 px on touch. A single choice and an own answer exclude each other, as today. A missing answer is not marked in red while the owner works. The strip says what is missing, and a press on that line moves the focus there.

### Files

| Need | Page | App |
| --- | --- | --- |
| See the file of the request | Picture on `--matte` or `--well` by the [backdrop rule](shared-ui-design.md#backdrops-for-pictures), else name and size | Serves verified bytes through a handle |
| Look at it | A press, or `Space` on the focused file | Opens the verified original in the native viewer, see [below](#a-look-that-counts) |
| Compare with an earlier version | **Compare** shows both side by side at the same size and names them "Now" and "Before" | **Compare** in the viewer: both originals, or one common clock for frames |
| Frames and sprite sheets | A still or a moving GIF | The present frame view: grid, play, pause, speed, scrub |
| Earlier files | Two lists: "From earlier questions" and "From earlier submissions". Each says how many there are and loads 50 at a time to its end | The same in the viewer |
| A file that is gone | "This earlier file was not kept." with its date | |
| A format that the page cannot draw | Name, size and **Look at the file** | Viewer |

- The viewer lies over the page in the same window and leaves the strip free. So the owner can look and then answer without closing it. `Esc` or a press on its close button ends it, and an answer ends it too.
- An earlier version and a submitted file are for comparison and never earn credit.
- In the browser, **Look at the file** opens the page's own inspector. It gives no credit, because the browser cannot answer such a request.

**Requested files.** Each file question has its prompt, **Choose file…**, and the chosen files with name, size and **Remove**. With `optional_explanation` a file gets one text field. The page asks, and the app opens the Finder panel, uploads, checks and keeps the file in the draft. An upload without an answer shows "Not certain that this file arrived" and **Check again**. Until ticket E is done, a question that accepts only a folder says "This needs a folder. An uploaded copy cannot hold one."

### Earlier answers

Each answer says what happened, with the words of the form that it answered:

```text
 Answered · 24 December, 9:10 AM
 Which release date?      Friday 8 January
 Note                     Keep Thursday free.
 Files                    plan.pdf
 Painter · Acknowledged
 Tester · Saved for pickup        All 24 receivers ›
```

- The first line is **Answered**, **Part of an answer**, **Question to the agent** or **Cannot do**.
- Delivery uses the four present words: Saved for pickup, Queued, Acknowledged, Delivery unavailable. They mean different things and are never merged. "Acknowledged" stands only for a recorded acknowledgment.
- The first three receivers stand with the answer. **All 24 receivers** loads the rest for exactly this answer, 50 at a time, with **Refresh**. This works for every answer, however old.
- The request brings the newest answers. **All 62 answers** loads the others, page by page, to the first one.
- An answer whose form was not kept shows the texts without a prompt and says "The question of this answer was not kept." It never borrows the labels of another form.

### Words for empty and broken states

| Situation | Text | Action |
| --- | --- | --- |
| Nothing open | "Nothing needs you." | |
| No match | "No request matches “date”." | Clear search |
| No tickets | "No ticket is assigned to you." | |
| Something is held back | "Your access does not include the files of this ticket." Never the same words as an empty list | |
| An older server | The part is absent. The page does not say that there is nothing | |
| The request is gone | "This request is no longer available." A saved draft or an uncertain answer stays below it | Next request |
| Opened from an alert, answered since | The request with its answer | |
| A read fails | The last good page stays, with "Not up to date" | Try now |
| Access ends | Texts, files and the strip are cleared at once | |
| The page fails to start or stops | The app shows Native with the reason and the same request | |

## The strip

The strip is native, in the same window, outside the web view and never covered. It draws from the app's own read and the app's own draft. Nothing on it comes from the page.

### What stands on it

| Line | Content |
| --- | --- |
| Question | The question that is answered. It is the neutral place that takes automatic focus |
| Where | Project and ticket key. **When the question and the title of the request differ, the title stands here too.** A notice without a ticket has its requester and age instead of a key |
| Why not yet | Only while something is missing: "Look at “start-page.png” first." or "Still to answer: “Backup window”." |
| Check | Only when the request has one: **Copy command**, and "In /work/example" with **Copy**. With several checks a menu names the question of each |
| Answer | The options, or one field **Your answer** |
| Actions | **Add a note**, **Ask a question…**, **Snooze**, and ⋯ with Send part…, Cannot do…, Cancel request…, Open project, Go on to the next request, Single-key shortcuts, Verification info |

- A question and a title count as equal when they differ only in spaces. In every other case both stand there, so a harmless title cannot stand for another question.
- A long form has several questions. Its strip has the title in the first line, and the statement names every question.
- Two requests with the same title differ on the strip by project, key, question, or requester and age. When all of these are equal, the strip adds the time to the second.
- **An option says what the agent wrote and that the agent wrote it:** a number and the text in quotation marks, 1 “Friday 8 January”. Buttons with a meaning for Checklist have fixed words: Approve, Changes requested, Decline, Not checked, Pass, Fail. So a text of an agent cannot pass for a command.

### One field for each purpose

An answer and a note are different things for the agent, so they never look alike.

| Field | Opens with | Label | Looks | Its button |
| --- | --- | --- | --- | --- |
| Answer to a text question | Always there | The question itself, "Your answer" for VoiceOver | Large, first | **Send answer** |
| Own answer to a choice | **Other answer…** | "Your own answer" | In place of the options | **Send this answer** |
| Note | **Add a note**, `N` | "Note to Painter" | Small, below a line, `--ink-2` label | None. It goes with the answer |
| Question back | **Ask a question…** | "Your question to Painter" | In place of the options | **Send question** |
| Cannot do | ⋯ | "Why you cannot do this" | In place of the options | **Send: cannot do** |
| Not checked | The button **Not checked** without a reason | "Why this was not checked" | In place of the options | **Send: not checked** |
| Cancel | ⋯ | "Reason, if you like" | In place of the options | **Cancel this request**, in `--danger` |

The last five store their text in the one `explanation` of the draft, as today. The label says what it is used for, and changing the purpose keeps the text.

### The statement

**Everything that a press sends beyond the pressed option stands on the strip in full before the press.** The statement is that list. The app builds it from the arguments that it would sign and not from the draft, so it cannot leave something out.

```text
 Set up the test server                                        Example · EX-30   ⋯
 You send
   Region                  “Europe”
   Size                    “Small”
   Who may log in?         Ana and the build agent
   Key file                deploy.pub · 1 KB
   Note                    The old server can go.
 The request closes.
 [ Send answer ]   Back
```

| What is sent | Then |
| --- | --- |
| The pressed option alone, or with a note that is wholly visible | No statement. The strip already shows it. One press |
| A question back, Cannot do or Not checked, and the draft holds no other answer and no file | No statement. One press after the text |
| The same, and the draft **does** hold answers or files | Statement: "Also sent: Region “Europe” · deploy.pub", because these go along |
| A part, or a long form | Statement |
| Snooze, Back to open | No statement. Nothing but the request |
| Cancel | The reason stands in its field |

- When a short statement fits into the low strip whole, it stands there with **Send answer** beside it. Else the filled button is **Review…**, and it opens the strip.
- **Files** stand by name and size. When two names are equal, each also gets its time and the first eight characters of its digest. Never a mere number of files.
- A text that is longer than its place shows **More answer text** or **More note text**, always visible and read by VoiceOver, and scrolls. What is hidden is sent too.
- **What the press does** is the last line: "The request closes." or "The request stays open. Still to answer: “Backup window”."

### Two heights

The strip measures its own content natively, at the present width and text size, before it shows it.

| Height | When | Limit |
| --- | --- | --- |
| **Low** | Everything fits | 40 percent of the content of the window |
| **Open** | A short form or a statement does not fit. The low strip then has the question, where, and one filled button: **Answer…** or **Review…** | The whole content of the window, over the page. Text scrolls, the button row stays |

An open strip is the same view in the same window, so the same guard watches it. `Esc` and **Back** make it low again and keep everything. A form never moves from the strip into the page because of its size.

Options are laid out in as many columns as their longest label allows. A label wraps to a second line and is never cut. The estimate below uses an average character of 0.52 em, 13-point labels and window sizes of the app. It shows where the change lies. Ticket D replaces it with measured heights.

| Content of a short form | Window | Text 100 percent | Text 180 percent |
| --- | --- | --- | --- |
| 2 options of 20 characters | 1,280 × 860 | Low, 121 of 323 pt | Low, 187 of 323 pt |
| | 900 × 650 | Low, 121 of 239 pt | Low, 187 of 239 pt |
| 4 options of 30 characters | 1,280 × 860 | Low, 121 pt | Low, 235 pt, two rows |
| | 900 × 650 | Low, 154 pt, two rows | Open, 331 of 598 pt |
| 8 options of 60 characters | 1,280 × 860 | Low, 221 pt, four rows | Open, 521 of 808 pt |
| | 900 × 650 | Open, 356 of 598 pt | Open, 521 of 598 pt |

So in the worst case that a short form allows, the owner presses twice and sees every option whole, without scrolling.

### States

| What the owner has done | Filled button | Also there |
| --- | --- | --- |
| Nothing yet, a file is waiting | **Look at the file** | Ask a question…, Snooze |
| Nothing yet, short choice | None. The options are equal | The options, Add a note, Ask a question…, Snooze |
| Nothing yet, approval | None | Approve, Changes requested, Decline, Not checked, Add a note, Ask a question…, Snooze |
| Text answer | **Send answer**, when there is text | Add a note, Ask a question…, Snooze |
| Part of a long form | None | **Send part…**, Ask a question…, Snooze |
| All that is required | **Send answer** or **Review…** | Snooze |
| The request is snoozed | As above | **Back to open** instead of Snooze |

- **An entry of ⋯ never sends.** It only shows its field and its button. A fresh press on that button sends.
- **After an answer** the page goes on to the next open request, and the strip says "Sending…" and then "Answered · Which release date?" for eight seconds, longer under the pointer or with focus. After the last one the page says "Nothing needs you." **Go on to the next request** can be turned off.
- **After a part** the request stays and the strip says "Part sent. Still to answer: “Backup window”."
- **A refusal** never moves the page. It says what is wrong and keeps every word.
- **No reply:** "It is not certain that this answer arrived." with **Check receipt**. **Retry original** appears only when the service says that it holds no such command and the form is unchanged.
- **A notice without a ticket**, such as a container conflict, has only **Snooze** and **Cancel request…**

A browser has no strip. A request that it may answer has its form and buttons in the page. For a protected one it says once: "Answer this in the Checklist desktop app."

### A look that counts

Credit for a look needs a **witness**: the app itself saw that the right file was in front of the owner. Asking for a file, setting an address or finishing a download is no witness.

| The app knows | How |
| --- | --- |
| Which file | The viewer holds the verified file of the pinned target: attachment, version, size and digest, for the present form of the present request |
| That it was drawn | By the kind of file, see below |
| That it was visible | The viewer's content is unobscured in the front window, by the same check as the strip, and at least 240 × 180 points or its whole size |
| For how long | One second without a break, on the monotonic clock of the app. Covering, minimizing, locking, another file, or a changed request starts it again |

| Kind | Drawn is |
| --- | --- |
| Picture, GIF, sprite sheet | The app's own view drew the decoded picture of this file |
| Video | The player shows its first frame, and the owner pressed Play |
| PDF, plain text | The app's own view drew the first page or the first lines |
| Any other kind | Quick Look gives no sign that it drew something. After one visible second the strip shows **I have looked at this file**, and that press is the witness |

- A file that cannot be decoded, an empty view and a failed download say "This file could not be shown" and give nothing.
- Credit belongs to one target of one form. A new form, a new file or another request has none.
- While a look counts, the strip says "Looking at “start-page.png”…" and then "Looked at", with the check mark. Then the 400 ms begin.

### When the request changes

The agent can revise a form, or the file under review can change, while the owner writes.

1. The app stops accepting presses at once. The strip says "The agent changed this request. Nothing was sent."
2. The page keeps showing what the owner was reading. Nothing moves under the pointer.
3. **Show the new version** is the one filled button. It keeps texts of unchanged questions and the note. Choices, files and looks start again, because they belong to the old version.
4. A dropped choice stays readable: "Before: Friday 8 January", beside its question. A file that was uploaded for the old version says "From the version before" and **Use it here**, when its question is still there.
5. The old draft is kept under the old form, as the draft scope does today.

A partial answer does not count as a change of the form, so it never starts this.

### Backup warning

The present card **Backup needs attention** stays native and stays above the page in both modes. It keeps its links to the ticket, request or note, **Open Storage settings** and **Dismiss backup alert…** A link to a request opens the shared page at that request. The browser shows no backup state, as its [read contract](web-client.md#milestone-2--scoped-read-projections-and-web-workspace) says.

## Keys, clicks and access

### Keys

| Key | Action | Where |
| --- | --- | --- |
| `⌘F` | Search the list. In a browser the key stays the browser's own, and `/` does it | Desktop |
| `↓` `↑` | Next or previous request | List, question line of the strip |
| `Return` | Open the request. On a strip button: press it | List, strip |
| `Space` | Look at the focused file. On a strip button: press it | Page, strip |
| `1` to `8` | Move to that option | Strip |
| `←` `→` | Between the options | Strip |
| `N` | Open the note and move there | Strip |
| `⌘Return` | From any field: move to the **one** filled button that sends | Desktop. In a browser `⌘Return` or `Ctrl+Return` sends, as a press on **Send answer** does |
| `⌘[`, `Esc` | Close the viewer, then the open strip, then back to the list | Page, strip |
| `⌘R` | Refresh | Page |
| `?` | List of keys | Page |

- **`⌘Return` when no button is filled,** as for equal options or a missing answer, goes to the question line. That is the neutral place. It reads the question and "2 options" or what is missing, and presses nothing. It never goes to the first option, because that would favor it.
- **`⌘Return` moves and does not send**, as CL-861 decided. Then `Return` sends. Today it is `⌘Return` and `Return` in the dialog, so the count is the same.
- Single keys rest while a text field has the focus, and one setting turns them off.
- `⌘2` opens Needs You, as today.

### Click budget

Counted from the present Mac code. Typing is the same in both columns.

| Task | Mac app today | Shared on the Mac |
| --- | --- | --- |
| Answer one choice | 3: option, Send, confirm | **1**. 2 when the options need the open strip |
| Approve after looking at a picture | 5: open, mark, choose, send, confirm | **2**: look, Approve. 3 for a file that only Quick Look can show |
| Fill four choices and send | 6 | **5**. 6 when the statement needs the open strip |
| Ask a question back | 3: menu, entry, confirm | **2** |
| Snooze | 3 | **1** |
| Cancel a request | 3 | 3, on purpose |
| Compare a file with its earlier version | 5 | **1** |
| See who received an old answer | 2 | **0** for the first three |
| Open the request of an alert | Not possible, see [fact 1](#what-the-source-shows) | **1** |
| Open one of Your tickets | 2 | 2 |

### Accessibility

The [rules of the design system](shared-ui-design.md#accessibility) apply. This page adds:

| Topic | Rule |
| --- | --- |
| Regions | `main` "Needs You", `region` named by the title of the request, and the strip "Answer to Which release date?, Example, EX-21" |
| **The whole context is always heard** | Leaving out a repetition is only for the eye. The request pane is labelled by the title in the row. The question line of the strip speaks question, title, project, ticket, requester and "blocks work", also when some of them are not drawn there |
| List | A list of buttons. The open one has `aria-current="true"`. Its name is the title, then "blocks work", project, ticket |
| Form | `fieldset` and `legend` for each question. A hint is tied with `aria-describedby` |
| Strip buttons | The whole meaning: "Answer Friday 8 January to Which release date?, in Example. Closes the request." A button that cannot act stays reachable and says why |
| Options | A group with the name of the question. "2 of 8". Arrow keys inside, one Tab stop |
| Statement | A list with the heading "You send". Each line is question, then answer. "3 more lines below" is spoken as long as something is out of sight |
| Low and open strip | "Review, expanded". The focus goes to the heading of the statement, and back to the button that opened it |
| Live region | One polite region, results only: "Answered. Next: Approve the new start page." |
| Focus | After an answer it goes to the question line, never to a button. Closing the viewer returns it to the file |
| Contrast | Text at least 4.5:1, borders at least 3:1. In a **selected** row the second line uses `--ink-2`, because `--ink-3` has only 4.43 on `--accent-soft` in dark mode |
| Text size | 200 percent browser zoom and 180 percent app text without lost function or sideways scrolling, the strip included |

Lowest contrast of each text color on `--bench`, `--sheet`, `--well` and `--accent-soft`, computed for this page:

| Token | Light | Dark |
| --- | --- | --- |
| `--ink` | 14.63 | 11.16 |
| `--ink-2` | 6.90 | 6.71 |
| `--ink-3`, not on `--accent-soft` | 4.95 | 5.92 |
| `--accent` | 5.47 | 5.61 |
| `--change` | 5.54 | 6.01 |
| `--accept` | 5.33 | 6.66 |
| `--stale` | 5.75 | 6.67 |
| `--danger` | 5.33 | 5.56 |
| `--edge`, borders | 3.22 | 3.02 |

### Web, Mac and Windows

| | Web | Mac | Windows, later |
| --- | --- | --- | --- |
| List, request, earlier answers, Your tickets | Page | The same page | The same page |
| Answer | Form in the page, unprotected requests only | Native strip | Off until its own audit passes |
| Drafts | Page memory, as today | Draft store of the paired app | Host |
| Look with credit | None | Native viewer with a witness | Native viewer with a witness |
| Finder or Explorer, alerts, badge, folder of a check | None | App | Host |
| Copy command | Browser clipboard after a press | Strip, the app's own copy of the text | Host |

The page asks the host what it can do and never looks at a platform name.

## Every function has a place

The rows are those of the [function list](shared-mac-web-functions.md#requests-conversations-work-and-review). N means that the native part does it. **None is removed.**

| Row | Function | Place on the shared page | Ticket |
| --- | --- | --- | --- |
| 126 | Requests, Snoozed, drill-down | Segment **Requests**, filters Open, Snoozed, Answered and All, search | A, B |
| 127 | Your Tickets and the attention count | Segment **Your tickets** with its count | B |
| 128 | Dock badge and its preference | Native, unchanged (N). An alert opens the exact request, and the count has [a rule](#alerts-badge-and-links) for where it leads | C |
| 129 | Instructions, fixed and own answers, text, partial | Request, short or long form, **Send part…** | B, D |
| 130 | Answer shortcut, drafts, changed form | `⌘Return`, draft in the app, [Show the new version](#when-the-request-changes) (N) | D |
| 131 | Clarify, cannot do, snooze, cancel, receipt | Strip (N). In a browser under the form | B, D |
| 132 | Earlier answers, original labels, delivery | [Earlier answers](#earlier-answers), every answer and every receiver | A, B |
| 133 | Finder upload, removal, explanation | Long form, **Choose file…** (N) | B, C, D |
| 134 | Copy or reference, relink | Copy: **Choose file…** (C, D). **Reference, relink and folders: open until [ticket E](#e--files-that-stay-on-the-mac) is done** (N) | E |
| 135 | Copy command | On the strip (N). In a browser beside the command | B, D |
| 136 | Comparison, earlier versions, Quick Look, looked at | [Files](#files), native viewer with a [witness](#a-look-that-counts) (N) | A, B, D |
| 137 | Frames and sprite sheets | Native viewer (N) | D |
| 138 | Owner verification, exact review answer | Request with its submitted files, strip (N) | A, B, D |
| 191 | Backup card, links, dismiss | Native card above the page (N) | C |

Rows of the later changes under ["Browser, requests and approvals"](shared-mac-web-functions.md#browser-requests-and-approvals):

| Function | Place |
| --- | --- |
| Reasons for missing files and looks, and for each action that is not possible | Line "why not yet" and the strip buttons |
| Clear only what was sent, keep a snoozed draft, say what remains | [Drafts](#drafts), receipt of a part |
| Close an item that left its filter, keep an uncertain action | The page goes on. The uncertain answer stays on the strip and in the list |
| Approve a device key or a grant, keep the pairing receipt | The present native sheet. The list keeps a place for its row (N) |
| Retry or discard an uncertain request in the browser | Unchanged |

**Approvals that sign a text of the project.** No row of that kind reaches Needs You today. A question that asks for approval of a file, for example a rule text, is an ordinary request with a target file, and the strip signs it after the look. The approval of a project's media context stays a native sheet of Media review.

## Read contract

### Reads

The browser calls these paths through the gateway. The Mac page uses the same paths behind `/v1/owner/web`. The strip never uses either: it reads the native routes.

| Need | Path | Right | State |
| --- | --- | --- | --- |
| List, search, counts | `GET /v1/workspace?surface=requests` with `project_id`, `owner_inbox_status`, `text`, `limit`, `cursor` | `needs_you_read` | Exists. More fields, own search |
| One request with its newest answers | `GET /v1/projects/{p}/requests/{r}` | `needs_you_read` | Exists. More fields |
| All answers | `GET /v1/projects/{p}/requests/{r}/answers` with `limit`, `cursor` | `needs_you_read` | **New** |
| Submitted and earlier files | `GET /v1/projects/{p}/requests/{r}/files` with `kind` (`submitted`, `earlier_request`, `earlier_review`), `limit`, `cursor` | `needs_you_read`, `ticket_detail_read` | **New** |
| All receivers of one answer | `GET /v1/projects/{p}/requests/{r}/recipients` with `answer`, `limit`, `cursor` | `needs_you_read` | **New** |
| Your tickets | `GET /v1/tickets` with one fixed `filter`, `facets=none`, `limit`, `cursor` | `tickets_read` | Exists. No change |
| Bytes of a file | `GET /v1/web/projects/{p}/tickets/{t}/attachments/{a}/{original or preview}` with exact version and digest | `projects_read`, `ticket_detail_read`, `media_read` | Exists. It already takes an exact earlier version. A test proves it for a replaced one |
| Live changes | `GET /v1/events` | `events_read` | Exists. [Classes](#live-changes) below |
| Backup attention | `GET /v1/queries/storage_status` | Owner only | Native card. Never on the page |
| Delivery, form, revision and file for signing | `GET /v1/projects/{p}/messages/{m}/deliveries`, `…/requests/{r}`, `…/review-requests/{v}/context` | Owner only | Native. Strip and desk only |

**The three new paths are paged reads** with the present cursors, validators and page rules. They need three new rules at the web edge: in the Fleet template `stacks/checklist/web-active.caddy.tmpl` and in its copy `apps/web/testing/edge.js`. Until the edge knows them, a browser gets 404 there and shows the newest answers with "Earlier answers need a newer server." No path takes a command.

**The fixed filter** of Your tickets is the one that the Mac app sends today: surface `tickets`, all states, assigned to `human`. That surface already leaves out done, canceled and archived tickets, so `counts.matched` is the count. The Dock uses `human_task_count`, which another statement computes. Ticket A tests both on a fixture with each spelling of the assignment. If they differ, both use one expression.

### New fields

An absent field means that an older server answered. New records stand in a new file `requests.rs` beside the present browser records. Counts, revisions, versions and sizes are decimal strings.

```rust
// RequestSummary. Never written on a media row
purpose: Option<String>,            // question, review, notice
task_key: Option<String>, requester: Option<String>, withheld: Option<Vec<String>>,

// RequestField
command: Option<RequestCommand>, explains_file: Option<bool>,

// RequestDetail, beside the present summary, description, fields, answers and target
form_identity: Option<String>,      // binds the browser's answer to the exact form
protected: Option<bool>, actions: Option<Vec<String>>, withheld: Option<Vec<String>>,
task_title: Option<String>, command: Option<RequestCommand>,
files: Option<Vec<RequestFile>>,    // the one exact target, or none
file_totals: Option<FileTotals>, forms: Option<Vec<AnswerForm>>, answer_total: Option<String>,

// Answer
action: Option<String>, complete: Option<bool>, explanation: Option<String>,
form: Option<String>,               // kept, not_kept, too_large
recipients: Option<Vec<AnswerRecipient>>, recipient_total: Option<String>,

// AnswerValue
result: Option<String>, custom_text: Option<String>,

record!(RequestCommand { text: String, expected: Option<String>, reason: Option<String>, has_folder: bool });
record!(RequestFile { attachment_id: String, task_id: String, name: String, version: Option<String>, sha256: Option<String>,
    size: Option<String>, media_type: Option<String>, kept: bool, form_revision: Option<String>, recorded_at: Option<String> });
record!(FileTotals { submitted: String, earlier_request: String, earlier_review: String });
record!(AnswerForm { revision: String, fields: Vec<RequestField> });
record!(AnswerRecipient { place: String, name: Option<String>, state: String });

pub struct AnswerPage { #[serde(flatten)] pub page: Page<Answer>, pub forms: Vec<AnswerForm> }
// files: Page<RequestFile>, recipients: Page<AnswerRecipient>
```

| Field | Source and rule |
| --- | --- |
| `purpose` | `review` when an open review request is bound, `notice` without a ticket, else `question` |
| `protected` | The same condition as `check_request` in `scope.rs`, from one shared function, so that the page and the refusal cannot differ |
| `actions` | `owner_actions` of the native read for the owner. For a browser, the same list without what it cannot do: empty for a protected request |
| `files` | The one target that `attachment.sql` proves |
| `answers`, `answer_total` | The newest answers, see [bounds](#bounds) |
| `forms` | Each form that a listed answer needs, **once**, with the exact revision and identity of that answer. An answer names it by `form_revision` and its options by ID. So 50 answers to 100 long options carry the option texts one time |
| `form` | `not_kept` when no form with that revision and identity exists. Then there are no labels |
| `answers[]` | `payload.action`, `complete`, `explanation`, `answers[].result`, `custom_text` |
| `recipients` | The first three, from the message that `response_continuations.sql` proves for that answer, with the number of all |

**`target` stays exactly as it is.** It has the manifest ID, attachment ID and digest today, and present browser pages use it to hide their form. So its three values stay in the reply. The new page uses `protected`, and `target` when `protected` is absent. It never draws a value of `target`.

**Newly left out on every host:** `direction_cursor`, other manifest IDs and digests, `requester_session_id`, message and delivery IDs, proof IDs, sessions, object keys, `reference_refs` with their local locators, and every folder. The strip reads what it signs by itself.

The decoders `decodeRequestDetail`, `decodeRequestAnswers`, `decodeRequestFiles` and `decodeRequestRecipients` check project, request and, for receivers, the asked answer, known words, well-formed digests and versions, unique rows, and that each answer with `form: kept` finds its form. A reply that breaks a rule is refused whole.

### Rights and withheld parts

| Part | Needs | Else |
| --- | --- | --- |
| Everything here | `projects_read`, `needs_you_read` on that project | 404 or no row, as today |
| `requester`, names of receivers | `agents_read` | `null`, and `withheld` has `requester` or `recipients`. States and numbers stay |
| `task_key`, `task_title` | `tickets_read`, and the ticket is not in the Trash | `null`, `withheld` has `ticket` |
| `files`, `file_totals`, the files read | `ticket_detail_read` | Absent, `withheld` has `files`. The files read answers `CAPABILITY_FORBIDDEN` |
| Folder of a check | Never on this path | `has_folder` is true, so the page can say that there is one |

**Withheld and older are different.** `withheld` absent: an older server, the page says nothing. `withheld` empty: the reply is complete, and an empty list means none. `withheld` with a name: the page says what its access does not include.

### Paths stay native

The structured `working_directory` of a check is a path on a machine. It never enters JSON of the gateway or of `/v1/owner/web`, a log or an error. The Mac shows it on the strip, from its native read, with **Copy**. A browser says "The folder is shown in the desktop app." What an agent writes into an explanation or a command is its own text and is shown as written.

### Bounds

A form and an answer each reach the server in a command of at most 1 MiB. The number of answers, forms, files and receivers has no limit. So no reply tries to hold all of them.

| Read | Holds | When there is more |
| --- | --- | --- |
| One request | The present form. The newest answers **with the forms that they need**, until 50 answers or 1 MiB is reached, cut between two answers | `answer_total`, and **All 62 answers** reads the answer pages from the start |
| Answers | 10 rows by default, at most 50, with their forms, cut between two answers at 2 MiB. At least one answer | The next page, to the first answer |
| Files | 50 rows of one kind | The next page. The three kinds never share a list or a limit |
| Receivers | 50 rows of one answer | The next page |

One answer with its form always fits into the 4 MiB of a page when both came through a command. An imported record can be larger. Then the answer comes with `form: too_large` and its own texts, and the desktop offers **Show in Native**. A present form that does not fit gives `RESULT_TOO_LARGE` as today, and the page offers the same.

A present browser page reads the same request path and shows up to 50 answers there. Before, it showed all of them, and nothing when they passed 4 MiB.

### One rule for the count

For the owner audience, the list uses the same rule as `workspace.sql`: no legacy kind is hidden, and a request of an archived project is not open. For a browser reader the present exclusion of installation matters stays. A test puts one request of each kind and state into one store and expects the same number in the native inbox, the page and the Dock source.

### Search

The search of this page is a statement of its own. It does not reuse `request_search.sql`, which reads raw records and stays with the native page.

| Text | Searched when the reader has |
| --- | --- |
| Title, explanation, prompts, option labels, command text and expected result, of the present form | `needs_you_read` |
| Own texts, chosen labels and explanations of saved answers | `needs_you_read` |
| Ticket key and title | also `tickets_read` |
| Requester | also `agents_read` |
| Notes about the request | also `ticket_detail_read`, and only notes that `owner_visible_message` and `browser_history_message` allow |

- **The rights come first.** The statement gets one list of projects for each right and builds the searchable text of a row only from parts that this reader may read there. Then it matches, counts and pages. So neither a row nor a number tells that a hidden text exists.
- Never searched: folders, IDs, names of JSON fields, revisions and digests.
- A test puts one unique word into each hidden part, searches for it with each right taken away, and expects no row and no count.

### Live changes

Each text on the page has something that tells when it is old. Classes are those of `activity/browser.rs`. An event kind that has none today is named.

| What changes | Event kind | Class today | Read again |
| --- | --- | --- | --- |
| Request, answer, snooze, cancel, form | `request`, `human_request` | `needs_you` | List, request |
| Title, state, Trash of the ticket | `task`, `ticket` | `needs_you`, `tickets` | List, request, Your tickets |
| State names, tags | `status`, `tag` | `tickets`, `taxonomy` | Your tickets |
| File replaced, renamed, unlinked | `attachment` | `tickets` | Request and open file lists |
| File removed from storage | `object` | None | See below |
| Review and its state | `review`, `finding` | `tickets` | Request, submitted files |
| Note, delivery, acknowledgment | `message`, `delivery` | `history` | Receivers and answers of the open request. The list **only while a search is on** |
| Name of a session | `session` | `agents` | Names of receivers |
| Project name, archive | `project` | `projects` | Projects, list |
| Rights | A changed grant | `reset` | Everything |

- **Classes of a path.** `describe` in `routes.js` gives: list `needs_you`, with `text` also `history`; request and answers `needs_you`, `tickets`, `history`; files `needs_you`, `tickets`; receivers `history`, `agents`. Your tickets keeps its present classes.
- **Validators.** `page_fence.rs` gets the families of the three new reads: answers `request`, `human_request`, `message`, `delivery`, `session`, `task`, `ticket`; files `request`, `human_request`, `attachment`, `object`, `manifest`, `review`, `review_request`, `task`, `ticket`; receivers `message`, `delivery`, `session`. `NeedsYou` gets `message` and `conversation` **only when `text` is set**. Without a search a note must not end every 304 of the list.
- **Object without a class.** An object that goes away makes the byte route answer 404. The page then says "This file is no longer kept" and reads the files again. Ticket A also adds `object` to the `tickets` class, so that the page learns it before a press.
- **The Mac** passes these kinds to this page by one table in its surface, not by the rule of Media review. Server and Mac read the same cases from `apps/macos/Tests/Shared/live-classes.json`.
- **Proof.** For each row of the table one test makes only that change, without a ticket event beside it, and expects the read to run and the page to change. A second test holds a reply back over the change.

### Compatibility

| Case | Result |
| --- | --- |
| New page, old server | New fields are absent. The page shows what it shows today. The desktop offers Native for this page |
| Old browser page, new server | The decoder drops what it does not know. `target` still hides the form |
| **Mac app of an earlier release, new server** | Its shared Media review page refuses unknown names. So `purpose`, `task_key`, `requester` and `withheld` are **never written on media rows**, and no other reply that this page reads changes. A test compares the media list byte for byte with the reply before the change |
| New page, old edge | The three new paths answer 404. The page keeps the newest answers |

### Budgets

| Read | Statements, whatever it contains | Bytes |
| --- | --- | --- |
| List | As today: fence, grants, one statement | 4 MiB |
| One request | 9: grants, request, target file, newest answers with their number, their forms, file names, proofs of delivery, first receivers, three file totals | 4 MiB, history at most 1 MiB of it |
| Answers | 7: fence, grants, answers, forms, file names, proofs, first receivers | 4 MiB, cut at 2 MiB |
| Files | 4: fence, grants, the candidates of one kind, their stored files | 4 MiB |
| Receivers | 4: fence, grants, proof, rows | 256 KiB |
| Your tickets | As today with `facets=none` | 4 MiB |

- The page asks for the files only when a total is above zero and its part is opened. So an ordinary request costs one read.
- The heavy fixture has 30 questions with 100 options, 50 partial answers that each choose 100 options of 1,000 bytes, 5,000 receivers, 300 files in each of the three lists and 40 forms. Each read takes at most 250 ms at p95 there, the gate that the Media review reads had to meet in CL-893. It is a limit and not a measurement. A test counts the statements for the smallest and the largest case and expects the same number.
- **New statements.** Seven are new or changed: list with search, request, answers page, forms by revision, proofs by answer, first receivers, and candidates of earlier submissions with a place to go on. The candidates of earlier forms and of one manifest are cut in memory today and get an offset. Each new statement goes into the catalog and passes the [SQL plan guard](../agents/code-quality-limits.md#sql-plan-build-guard-cl-691).
- **No new exception.** `retained_inspection.sql` has one from before (`2af215080f83`, a `uuid` compared as text). The new reads call it unchanged. If its text must change, the comparison is repaired and the exception is removed in the same commit.
- **No migration is expected.** If the guard asks for an index, plan it as its own ticket.
- The request read has no validator, as today. The three new reads have one.
- The new projections are a crate of their own, `checklist-store-request-browser`, because `checklist-store-project-access` is full. `forms.rs` and the request detail move there. The crate map in [architecture](architecture.md#workspace-and-crate-boundaries) changes with it.

### What the browser may do

The browser sends exactly `human_request_answer`, `human_request_snooze`, `human_request_cancel` and `message_send`. This page adds none.

**Send part**, **Ask a question** and **Cannot do** are values of `human_request_answer` that the server accepts from a browser today, under the same grant and only for unprotected requests. The present page offers no button for them. Row 129 of the function list names the missing partial answer as a gap. The reviewer of ticket B confirms on the real gateway that the four names in `BrowserAction`, the gateway, the service and the owner policy did not change.

The browser never answers a protected request or one with a requested file. It gets no draft store, no look with credit, no strip and no backup state.

## Mac host contract

### Several pages, several projects

`DesktopHost` keeps its rules: one signed bundle, one main document, one view generation, increasing request numbers, closed core operations, no network, no page command that signs. What belongs to one page moves behind one interface, the **surface** of a page:

| A surface says | Media review | Needs You |
| --- | --- | --- |
| Projects | One | All that the window shows, at most 2,048 |
| Start | Project, tab, round, item | List, or one request |
| Reads | The present media reads | The six JSON reads of this page, with the exact filter for Your tickets |
| Field names of replies | The present list | The list of this contract |
| Files | Displayed rounds and examples | Files of the displayed request |
| Operations | The present media ones | The table below |
| Changes that matter | `changesMedia` | The [table of live changes](#live-changes) |

**The interface is open.** It is a `package` protocol, and a page is added by registering it from outside. The host has no list of pages. So Tickets (CL-864) and Agents, Activity, Overview and Project Info (CL-865) add theirs from modules of their own and never edit `ChecklistSharedWeb`.

**A surface gets a reader and not the client.** The reader can do two things: ask for a read that this surface has listed, and for the bytes of a file that this surface has listed. It cannot sign, send or name any other address.

```swift
// Every type here is declared in ChecklistSharedWeb. None comes from ChecklistTransport, so a surface does not import it.
@MainActor package protocol PageSurface: AnyObject {
    var projects: [PageProject] { get }
    var start: [String: String] { get }                        // written into the address by the host, never by the page
    var capabilities: [String] { get }
    var routes: [PageRoute] { get }                            // fixed words and IDs, query names with their rules, JSON or plain text
    var replyFields: Set<String> { get }                       // every name that may reach the page, at every depth
    var cursorNames: [String: String] { get }                  // field of a reply → query name: next_cursor → cursor
    var requests: [String: PageRequestRule] { get }            // kind → exact fields, byte limits, needs a real press
    func accepts(_ address: PageAddress) -> Bool               // what a pattern cannot judge, as the one fixed filter
    func delivered(_ reply: PageValue, for address: PageAddress) throws
    func lists(_ file: PageFile) -> Bool                       // only what a delivered reply named
    func classes(of change: PageChange) -> [String]
    func perform(_ kind: String, _ fields: [String: String]) async throws -> [String: String]
    func end()
}

package protocol PageReader: Sendable {
    func read(_ address: PageAddress) async throws -> PageValue
    func bytes(of file: PageFile) async throws -> PageFileHandle
}

package final class PageRegistry {                             // the app fills it at start
    package func register(_ name: String, _ make: @escaping @MainActor (any PageReader) -> any PageSurface)
}
```

- **The host decides first, a surface can only narrow.** The host checks sender, origin, generation, number, kind, fields and sizes, then the address, then the project. Only then it asks the surface. Nothing that a surface answers can widen this.
- **Routes belong to the surface, addresses to the host.** `NativeProjection` stays the one parser: printable ASCII, canonical selectors, allowed escapes, sizes, no repeated name. A new read is a line in the surface, and what an address may contain does not change with it.
- **Cursors are masked by the host** for every name in `cursorNames`, at every depth: `next_cursor`, `previous_cursor`, `more_members` or another. A mask is bound to view, generation, route, list, scope and query, and is refused for any other list before anything leaves the app.
- **A reader belongs to one surface of one view.** It refuses an address outside `routes` and `projects`, a file that `lists` does not name, and everything after `end()`.
- `ChecklistSharedWeb` keeps the `ChecklistClient` behind the reader and has no `@_exported` import. Only the entry points that the app itself calls take a client, as `MediaPage` does today. A test compares the exported names with a stored list that marks them, and fails when a surface module uses a marked one.
- A reply with a row of a project outside the scope is refused whole.
- When one project is revoked, its rows, files and strip go at once, and the list starts again. The page stays for the others. When the last one is revoked, the page closes.
- A browser link such as `#surface=inbox` never chooses the scope. The host does.
- Media review becomes the first surface without a change of its behavior.

### What the page may ask

Every request carries the view, its number and only the fields of its line. The host resolves all of them against replies that it delivered to this view. Unknown kinds or fields are refused.

| Kind | Fields | What the host does | Needs a real press |
| --- | --- | --- | --- |
| `request_selection` | `project_id`, `request_id`, `revision`, `form_revision` | Reads the request itself, draws the strip, answers with a **presentation** | |
| `deselect` | | Clears the strip | |
| `draft_edit` | `presentation`, `field_id`, `seen`, `value` | Takes the value over, see [drafts](#drafts) | |
| `choose_file`, `remove_file`, `check_file` | `presentation`, `field_id`, `files_seen`, and the view's number of the file | Finder, removal, or the receipt of the upload | Yes |
| `look`, `compare` | `presentation`, list, and the view's number of one or two files | Opens the native viewer | Yes |
| `open_ticket`, `open_project` | `project_id`, `task_id` | Native navigation | Yes |
| `native_sheet` | `approval` or `media_receipts` | Opens the present native view | Yes |
| `place` | At most 8,000 bytes, as [today](web-client.md#the-place-after-a-dropped-connection) | Keeps list, filter, request and scroll position. Never the search text or an answer | |

- **The presentation** is a random value that the host makes for what the strip shows: project, request, revision, form, review and target file. Any change of these makes a new one, and the old one is refused. So a late or invented request about the request before, or about one with the same title, reaches nothing.
- **A real press** means that the host itself saw a genuine mouse or key event for this web view at most 500 ms before, by the same test as the strip. One event serves one request. A script alone opens nothing.
- **No kind signs, sends, snoozes, cancels, retries, acknowledges, gives credit, writes to the pasteboard or starts another app.** Each one opens a native view, moves inside the app or edits the draft that the strip will show. So a hostile page has nothing to call, also when it uses a real press of the owner for another kind than the owner meant.
- One field has at most 8,192 bytes today. `draft_edit.value` gets its own limit of 65,536 bytes, because a text answer may have 16,000.
- The app may ask the page for five things: `refresh`, `move`, `select` a request, `find`, and `show_field` for a missing answer. None of them decides anything.

### Drafts

**One owner, one desk.** `RequestDesk` holds the draft of one request for all windows and for both pages, as `MediaRoundDesk` does for a round. It keeps the present scope: project, and a digest over request, form revision, form identity, review and target files.

**A change is the app's before the page goes on.**

1. The page sends `draft_edit` in the same event in which the text changed. It has no timer and no queue, also while a word is composed.
2. The host puts the value into the desk **while it receives the message**, before any other work and outside its limit of 32 waiting requests. From here on, a crash of the page loses nothing. The reply says `held`, with the new version of this field.
3. The desk starts to write at once. While one write runs, later values wait for the next, and only the last one is written. When it is on disk, the page gets `saved` with that version. The native page writes on each change today, so this costs no more.
4. The page is silent while a change is `held` or `saved`. After two seconds without `saved` it says "Not saved yet", and after a failure the reason.

| It ends | Lost |
| --- | --- |
| The page, at any time | Nothing that an event handler has finished |
| The app, by Quit | Nothing. The app writes first, or [asks](#when-the-draft-store-is-full) |
| The app, by a crash | What was typed while the last write ran |

**Two places write at once.** Each field has a version, and `seen` names the one that the page drew last.

| Case | What happens |
| --- | --- |
| Different fields | Both stay |
| The same text field, `seen` is current | The value is taken |
| The same text field, `seen` is older | **Both texts stay.** The one that was there first stays in the field. The other one is saved beside it, and both windows show "Also written in another window: “…”" with **Use this** and **Remove** |
| A choice, `seen` is older | The newer press counts, and all windows show it. A press on Send always pins what its strip shows |
| A file list, `files_seen` is older | Refused, and the page draws the present list. No upload is thrown away |

The page never writes over a field that is being typed in. It shows the news beside it.

**Files.** An upload belongs to the form for which it was started. When it ends after the form changed, it is recorded in the draft of the old form, and the new one offers **Use it here**. Today it is dropped.

**After sending,** the desk clears a field only when its version is the one that was sent. What was typed since stays. An upload that waits for its receipt stays. A receipt that arrives after a restart or a changed form is matched by command ID and clears only its own versions.

**After revocation** the draft is not shown. The store keeps or removes it by its present rules.

**To be exercised:** a crash of the page before the reply and between two keys, a crash of the app during a write, two windows in one field and in two, a change of the form during typing and during an upload, a receipt after a changed form and after a restart, and each limit of the store reached by one byte or one entry.

#### When the draft store is full

The limits stay as they are. Reaching one never costs a word.

| Limit | What the owner sees | What the app does |
| --- | --- | --- |
| 512 KiB or 32 drafts | "This text is not saved yet. The store for drafts on this Mac is full." with **Show saved drafts…** and **Copy my text** | Keeps the text in the desk, visible and usable, also across a switch, a reload and a dropped connection. It tries again after each change of the store |
| 16 unsettled commands, or no room for one more | The send button is off: "Check an uncertain answer first." with **Show them** | Checks the room **before** it asks for an admission. Nothing is signed, and the draft stays |

- **Show saved drafts…** lists request, project, size and age. The owner opens or removes one, with a confirmation. The app never removes text by itself. It may drop a draft without content, and one whose request is answered and whose receipt is recorded.
- Quitting with unsaved text asks "1 answer is not saved": **Stay**, **Copy and quit**, **Quit without it**.
- An answer can be sent from the desk while its draft is not on disk, when there is room for the command.
- One legal form can be larger than the whole store, see [fact 13](#what-the-source-shows). Then these rules hold for it alone. A larger store would change the format of the journal and is not part of this design.

### Alerts, badge and links

The Dock badge, its preference, the permission and the alerts stay native, and their counts keep their present reads.

**An alert knows its request.** `DesktopAlertReads` keeps `request_id` and, for a review, `review_id` when it makes the alert. The link is a new case `needsYou(project, request, review)` beside the present ones, so alerts that an older release left on screen still decode.

On opening, on both pages:

1. The app reads the request by its ID. That works for open, snoozed, answered and canceled requests.
2. When the alert has a review and the request now belongs to another one, the page shows the request as it is, with "This request changed since the alert."
3. An answered request shows its answer. It needs no review context, so nothing fails on `human_pending`.
4. An old alert without a request ID opens Needs You and says "Open the request from the list."
5. A project that this window may not read gives "This request is no longer available." and no name. Search and filter are set aside for this visit.

**A count has no single request, so it has a rule.** **Needs You** in the sidebar, `⌘2` and the new entry **Needs You (3)** in the Dock menu all lead to:

| In this order | Opens |
| --- | --- |
| This window had a request open, and it is still open | That request |
| Exactly one request is open | That request |
| Several are open | The list, at the first row that blocks work, else at the first row. No request is opened |
| None is open, and there are Your tickets | **Your tickets** |
| Nothing | "Nothing needs you." |

A press on the Dock icon itself brings the app forward, as today. It moves nothing, because the owner may be in the middle of something. Only when no window is open does it open one, and then by this table when the badge is not empty.

### Switch and fallback

Needs You gets its own **Shared | Native** switch, remembered for each window under its own key. **Native is the default.** With every switch on Native the app makes no web view. Both pages show the same request after a switch. Failures return to Native with the reason, as [Media review does](ui.md#shared-media-review).

`⌘F` goes to the search field of the list through the page call `find`. Media review keeps its own Find bar.

## Security of an answer

All seven rules and the 23 cases of the [test contract](shared-mac-web.md#test-contract-for-a-decision-on-a-shared-page) apply. The strip uses the same `StripGuard`, `StripInput`, `DecisionButton` and `StripVisibility` as Media review. **They are moved, not copied.** The table says what each rule means for an answer.

| Rule | For an answer | Refuse, and prove by this fault |
| --- | --- | --- |
| 1 · Intent only | The page names a row and edits a draft. The app builds method, arguments and command ID from its own read and its own desk | A message with `answers`, a method or a command ID. *Fault:* let the page's copy of the draft reach the arguments |
| 1 · What is signed is seen | For **every** verb the strip shows question, project and all that goes along: answers, own texts, file names, note or reason. The statement is made from the arguments | A question back with a filled draft, a second file, a question that differs from the title. *Fault:* build the statement from the draft, or show a number instead of names |
| 1 · Hidden text | **More answer text** or **More note text** while a part is out of sight | A 4,000-character answer whose last line differs. *Fault:* compare only the visible part |
| 2 · Exact form | Pinned at the press: installation, project, request, revision, form revision and identity, review request and its revision, manifest and digest, ticket revision, direction cursor, target file with version and digest, each file of the answer with ID, version and digest, versions and bytes of the draft fields | Change each one alone during a held read. Nothing is signed, and the draft stays. *Fault:* skip one comparison in turn |
| 2 · Substitution | A new presentation for each change. Same title, same number of files and same option texts do not make two requests equal | Swap to a request with the same title, options and number of files. Swap one file for another with the same name and size. *Fault:* compare titles and numbers |
| 3 · Real look | A [witness](#a-look-that-counts) for exactly the pinned target. An earlier version, a submitted file, the picture in the page and a page message give none | A file that fails to open, an empty view, a covered or tiny viewer, 999 ms, a wrong digest, a target that changes after 900 ms, a `look` of the presentation before. *Fault:* give credit when the address is set |
| 3 · Visible strip | The whole strip, low or open, is unobscured in the front window from settling to release | A sheet, menu or other window over it. *Fault:* trust the window's visibility bit |
| 4 · 400 ms | Nothing on the strip changed for 400 ms before the press began, and every key and button was released. Opening the strip, a changed button row, a credit for a look and a new height each start it again | 399 ms, a held key, an option that changed its text, number or place, a live update. *Fault:* drop the settle check |
| 4 · 500 ms | Press and use lie within 500 ms, on one control. A second click of a double click never counts, also not on the button that takes the place of **Review…** or on the next request | 501 ms, a double click over each of these moves. *Fault:* reset the click history on a new request |
| 4 · No borrowed press | No focus on a button by the app. Scripts, posted messages and synthetic events do not press. A menu entry only shows its button | Script events in the page, `performClick`, a click on ⋯ that ends on a button, a script that asks for `look` or `choose_file` without an event. *Fault:* use the button's target and action |
| 5 · One press, one answer | The desk reserves the request before the first wait. A second window, the native page or a second press joins or is refused | Two windows at once. *Fault:* reserve after the wait |
| 5 · Lost reply | The same command ID is checked, also after a restart. No update sends by itself | Reply lost after commit. *Fault:* make a new ID on reload |
| 6 · Text is text | Titles, prompts, options, file names and names of agents are plain text without direction marks. Agent text stands in quotation marks on the strip | An option "Cancel request", a file name with markup, a title with direction marks. *Fault:* draw an option without marks |
| 6 · Secrets | No token, cursor, proof, session ID, folder or upload address reaches the page, a log or an error | Canaries in every field and refusal. *Fault:* pass a refusal body on |
| 7 · Browser | Four commands, unprotected requests only | A browser with all grants tries a protected answer, a file and a snooze of a protected request. *Fault:* add a fifth name |

- An option of a short form is signed by its ID. The press pins the ID **and** the text that the button showed.
- **Verification info** in the ⋯ menu shows request, revision, form, review, target digest and the full digest of each file.
- **Rest risk,** as in CL-857: a local program with the Accessibility permission of macOS can press like assistive technology. This gate protects against the page and not against such a program.

**The same arguments on both pages.** Shared and Native use one desk and one `OwnerRequest.action`. The table is the common test set of all tickets, stored once as `apps/macos/Tests/Shared/request-cases.json`. Each case also has the lines of its statement:

| Case | Method | What stands beside the pinned fields |
| --- | --- | --- |
| Text, single choice, own answer, several choices | `human_request_answer` | `response: answered`, `answers` with `text`, or `option_ids` in byte order and `custom_text` |
| Approval, check | The same | `answers[].result` |
| Complete answer to a request with a target | The same | Also `inspected_evidence` with attachment, version and digest |
| Not checked | The same | `result: not_checked` and `explanation`. No `inspected_evidence` |
| File | The same | `files[].object_refs`, and `explanation` when asked |
| Part | The same | `partial: true` |
| Question, cannot do, with an empty and with a filled draft | The same | `response: clarification` or `cannot_do`, `explanation`, and the answers and files of the draft |
| Snooze, back to open | `human_request_snooze` | `snoozed` true or false |
| Cancel | `human_request_cancel` | `reason` |
| Reference, from ticket E on | `human_request_answer` | `files[].reference_refs` with attachment, revision and digest. Never beside `object_refs` in one file answer |

## Modules on the Mac

Lines are counted as the build does, without linked files, at `90dc6a31`. The limit is 5,000 for each target and each test target. The last two columns are planned.

| Target | Now | After the move | At the end | Content |
| --- | --- | --- | --- | --- |
| `ChecklistTrustedControls`, new | | 458 | 560 | `DecisionButton`, `StripInput`, `StripVisibility`, `StripInk`. New: text size, wrapping labels |
| `ChecklistNeedsYou`, new | | 1,842 | 4,000 | Moved: the native inbox, request, approval and answer files, 12 in all. New: `RequestDesk`, strip, statement, viewer with its witness. **No WebKit** |
| `ChecklistSharedNeedsYou`, new | | | 600 | The surface: routes, field and cursor names, displayed requests and files, classes of a change. Made with a reader and a small `NeedsYouDesk` protocol of values |
| `ChecklistNeedsYouPlace`, new | | 45 | 450 | Moved from the app: the place with the backup card, and its reads. New: joins desk, strip and surface, the switch, the Finder panel |
| `ChecklistSharedWeb` | 4,179 | 3,721 | 4,150 | The host, `PageSurface`, several projects, Media review as a surface. **No page of another module** |
| `ChecklistApp` | 4,999 | 4,970 | 4,990 | Wiring only |
| `ChecklistOwner` | 5,000 | 3,158 | 3,158 | Media decisions, notes, inspection view |
| `ChecklistTransport` | 5,000 | 4,828 | 4,870 | Gives `OwnerInboxProjection` to `ChecklistEvidence`. New: list of drafts, room in the store |
| `ChecklistEvidence` | 1,585 | 1,775 | 1,775 | Gains that file and the file hash that uploads and media intake share |
| `ChecklistMedia` | 4,997 | 4,998 | 4,998 | One import line |
| `ChecklistPreferences` | 3,034 | 3,034 | 3,080 | Alerts with both IDs |
| `ChecklistOwnerActionsTests` | 5,000 | 4,500 | 4,500 | Two files about requests move out |
| `ChecklistStorageSettingsTests` | 4,984 | 4,536 | 4,600 | Three files about requests move out |
| `ChecklistNeedsYouTests`, new | | 948 | 3,100 | The five moved files, then D's tests |
| `ChecklistNeedsYouPlaceTests`, new | | 268 | 1,200 | The moved render test, then C's tests of both modules |
| `ChecklistSharedWebTests` | 3,409 | 3,409 | 3,800 | Host tests |

```text
TrustedControls ◀── NeedsYou ◀──────────────┐
       ▲                                    ├── NeedsYouPlace ◀── App
       └── SharedWeb ◀── SharedNeedsYou ◀───┘
```

| Module | May import, beside Foundation and SwiftUI | Never |
| --- | --- | --- |
| `ChecklistSharedNeedsYou` | `ChecklistSharedWeb` | `ChecklistTransport`, WebKit, any module that signs |
| `ChecklistNeedsYou` | `ChecklistTrustedControls`, `ChecklistOwner`, `ChecklistEvidence`, `ChecklistStyle`, `ChecklistTransport`, `ChecklistWatchCore` | WebKit, `ChecklistSharedWeb`, `ChecklistSharedNeedsYou` |
| `ChecklistNeedsYouPlace` | Both sides. It gives the client to the desk alone | |

- **The border is checked in three ways, and each fails by itself.** The import lists above. The exported names of `ChecklistSharedWeb` against a stored list. And a surface that is made with anything but a reader and values, or that names `ChecklistClient`, `OwnerAction` or `submit`. [Tickets](shared-tickets-design.md) checks its own border the same way.
- `ChecklistSharedWeb` ends with about 850 free lines, and the pages of CL-864 and CL-865 need none of them.
- Shared test helpers live in one helper target. They are neither copied nor linked, because both fail the quality check in a new target.

## The work in five tickets

CL-863 stays the parent. It keeps its seven acceptance items and becomes the **join**: it brings the results together, runs the function list and the measurements, and adds no function. Nothing here waits for CL-862.

### Measured cost of Media review

Added lines from the commits of each ticket on `main`, by `git log --numstat`, without documents, data and lock files.

| Ticket | Work | Source | Tests |
| --- | --- | --- | --- |
| CL-858 | Manifest, splits, tests in the Mac's engine | 1,203 | 409 |
| CL-859 | Embedded host and switch | 1,745 | 1,160 |
| CL-860 | Whole rounds on the page | 3,593 | 2,085 |
| CL-861 | Decision strip | 2,153 | 1,277 |
| CL-892 | Clip reader and player | 1,476 | 893 |
| CL-893 | Seven reads | 6,621 | 4,456 |
| CL-895 | Mac wired to the reads and sheets | 1,008 | 817 |
| CL-897 | Each thing once | 112 | 156 |
| | **Sum** | **17,911** | **11,253** |

Needs You should need about half of that source. It extends two reads and adds three small ones. Host, strip controls and bundle exist. And of the 2,469 lines in `NeedsYou/`, only 1,317 belong to this page. The rest is for media decisions and notes.

| Ticket | Source | Tests | Nearest measured ticket |
| --- | --- | --- | --- |
| A · Reads | 1,800 | 1,800 | CL-893, five reads instead of seven, two of them present |
| B · Page | 1,700 | 1,500 | CL-860, without rounds, takes and directions |
| C · Host and links | 1,450 | 1,300 | CL-859 and CL-895 |
| D · Desk and strip | 2,300, and 2,490 moved | 2,150 | CL-861, with a form, drafts and a viewer |
| E · Local files | 1,300 | 1,300 | None. New authority code |
| **Sum** | **8,550** | **8,050** | |

These are planning figures, made by comparison. They can be wrong by half or double. D is the largest and has the least room: when it passes 2,800 lines, the viewer with its witness becomes a ticket of its own. Each ticket records its real numbers.

### Who changes which file

**Each file has one writer in each phase.** A phase ends with a reviewed commit on `main`, and only then does the next writer start.

| Phase | Ticket | Writes, alone |
| --- | --- | --- |
| **0 · Move** | D, first commit | Everything in `apps/macos/` except `Tests/Shared/`. A and B run beside it |
| **1 · Work** | A | `server/**`, [api.md](api.md), [web-client.md](web-client.md), [architecture.md](architecture.md), `Tests/Shared/request-cases.json` and `live-classes.json`. In Fleet: the edge template |
| | B | `apps/web/**` |
| | C | `Package.swift` for one target, `Sources/ChecklistSharedWeb/**`, `Sources/ChecklistSharedNeedsYou/**`, `Sources/ChecklistNeedsYouPlace/**`, `Sources/ChecklistApp/App/**`, `Sources/ChecklistApp/Settings/DesktopAlert*.swift`, `Sources/ChecklistApp/Storage/StorageSettingsView.swift`, `Tests/ChecklistSharedWebTests/**`, `Tests/ChecklistNeedsYouPlaceTests/**`, `Tests/ChecklistStorageSettingsTests/**` |
| | D | `Sources/ChecklistTrustedControls/**`, `Sources/ChecklistNeedsYou/**`, `Sources/ChecklistApp/OwnerActions/**`, `NeedsYou/**` and `Evidence/**`, `Sources/ChecklistApp/Transport/OwnerCommandJournal.swift`, `Tests/ChecklistNeedsYouTests/**`, `Tests/ChecklistOwnerActionsTests/**`, `Tests/ChecklistTransportTests/**` |
| **2 · Local files** | E, after A, C and D | The files of [its list](#e--files-that-stay-on-the-mac). A, C and D are done and write nothing |
| **3 · Join** | CL-863, after B and E | `Bundle/WebApp.sha256`, [ui.md](ui.md), this page |

- Paths without a start are in `apps/macos/`. A file that is not listed is changed by nobody. A ticket that needs it asks the orchestrator.
- **`Package.swift` and `affected_checks.py` have one writer in each phase:** D in phase 0, C in phase 1 for `ChecklistSharedNeedsYou`, E in phase 2. A target needs a real file when it is made, so the empty one waits for C.
- A child that finds an error in this contract reports it in its hand-in. Only the join edits this page and `ui.md`.
- `server/Cargo.lock`, `server/Cargo.toml` and `server/sql/catalog.json` belong to A here, and CL-744 changes them too. The orchestrator plans A beside it.
- **Tickets and workspace pages.** After phase 0, CL-864 and CL-865 can create their modules. After C's first commit, `PageSurface`, `PageReader` and several projects are on `main`, and their surfaces can start. Their web parts wait for B, their server parts for A. They edit neither `ChecklistSharedWeb` nor each other's modules.
- Warm trees only, as the [build rules](../agents/project-rules-cleanup.md#build-and-check-efficiency-owner-direction-29-november-2026) say. C and D both build Swift, so they take turns in the one warm Mac lane.

### A · Server

**"Give the shared Needs You page the files, original labels, delivery and search of a request"**

*Does* the [read contract](#read-contract): new fields, three paged reads, rights, search, live classes, one count rule, the new crate, decoders, budgets, edge template. In `checklist-web-core` it also puts the form rules once, as `requestState`, see [interfaces](#interfaces). The browser page uses it. The Mac compares its own rule with the same cases.

*First commit:* the records with their decoders, example replies and both case files, so that B, C and D can test against them.

*Done when*
1. An approval, a check, an own answer, an explanation and a part each show their value and the labels of their own form. A replaced form never lends its labels.
2. 50 partial answers with 100 chosen options of 1,000 bytes, 62 answers, 5,000 receivers and 300 files of each kind can each be read to the last one.
3. The count is the same in the native inbox, the owner's list and the Dock source for every kind and state.
4. The media list is byte for byte the same as before, and a present browser page still hides its form for a protected request.
5. Each read takes the same number of statements for the smallest and the largest case and meets the time gate. `sql_plans` passes with no new exception.
6. With each right taken away, no reply, count, search result, 304 or error tells what it hides. No reply has a folder.
7. Each row of [live changes](#live-changes) alone makes its read run again.

### B · Page

**"Draw Needs You as one minimal page: list, Your tickets, one request, its form and earlier answers"**

*Does* [the page](#the-page) with keys and accessibility, in new modules beside the present ones, each at most 270 code lines. `inbox-view.js` goes, and its media part moves to a module of its own. The page asks for each capability and works without a host. Its requests to the app are the [table above](#what-the-page-may-ask), tested against a scripted host.

*First commit:* pictures of the five main states in light and dark, for a UI review before the rest.

*Done when*
1. Every row of [the function table](#every-function-has-a-place) that names B works in Chromium and WebKit at 1,280, 1,100, 900, 375 and 320 px, light and dark, and at 180 percent text.
2. No text stands twice outside [the rule](#say-each-thing-once), and no ID, digest, revision or form number is visible. A test counts the texts of the drawn page and searches it for the IDs of the fixture.
3. Each text pair has at least 4.5:1, measured on the drawn page.
4. No change of a field waits for a later event. The scripted host ends the page after each single key and finds that key and every earlier one.
5. The page passes the real server chain and the real edge with the three new paths.
6. The browser's four commands are unchanged, and a lost reply keeps its exact Retry or Discard.
7. An old server and an old edge still give a usable page. Media review passes all its present tests.

### C · Host and links

**"Open the shared Needs You page in the Mac app, with several projects, file choice, alerts and its own switch"**

*Does* the [host contract](#mac-host-contract): `PageSurface`, several projects, the closed table of requests, the real press, file handles, Finder panel, switch, fallback, `⌘F`. And all links **up to the request**: alerts with both IDs, the rule for the count, backup and note links, the entry in the Dock menu. For drafts, uploads and the viewer it calls [D's desk](#interfaces). The backup card stays where it is.

*First commit:* `PageSurface`, `PageReader` and the registry with several projects, and Media review as the first surface. CL-864 and CL-865 can then start their surfaces.

*Done when*
1. Alerts of a request and of a review open the exact request, while it is open, snoozed, answered, canceled and bound to another review, on both pages, against a **real** server and not only a fake one. An alert of the release before opens the list.
2. Each row of the rule for the count is exercised from the sidebar, `⌘2` and the Dock menu.
3. A test surface in a module of its own, which imports only `ChecklistSharedWeb`, registers itself, opens a page and pages through a list with two cursor names. Its reader refuses an unlisted route, a foreign project, an unlisted file and a cursor of the other list.
4. Media review behaves as before, with its present tests and with the switch of Needs You on and off.
5. A row, file or change of a project outside the scope is refused. Revoking one project clears its data and keeps the others.
6. Every kind in the table is refused with a foreign project, an old view, an old presentation, an unknown field, a file that was not displayed, or without a real press where one is needed.
7. With both switches on Native, no web view exists. A crash, a damaged file and a failed start each return to Native with the same request.
8. The page and Native are compared in ten paired runs: first content, search, a live change and memory, by the [page gates](shared-mac-web.md#renderer-decision-after-the-follow-up) of CL-857.

### D · Desk and strip

**"Answer requests and reviews from one native strip, with one saved draft for both pages"**

*First commit, a pure move, phase 0:* the new targets, the moved files, `package` where the module line now cuts, the import lines, and the tests of the moved types. Tests move **before** lines are added, because two test targets are full. No behavior changes, and the whole Mac suite passes.

*Second commit:* the [desk](#interfaces) with the native page as its first user, so that C can call it. With it the native `followLink`, which D now owns, opens a request by its ID through the request read.

*Then* the [strip](#the-strip) with **Copy command**, the statement, the viewer with its witness, [drafts](#drafts), the full store, the changed form and [security](#security-of-an-answer). The native page moves to the same desk and keeps its look.

*Done when*
1. Every case of `request-cases.json` gives the same signed arguments from both pages, and the statement has exactly the lines of the case.
2. All 23 protection cases and the added ones pass, and each named fault makes its test fail.
3. A look counts only with its witness, for each kind of file, and never for a failed, hidden, tiny or replaced one.
4. Every point that [drafts](#drafts) names under "To be exercised" keeps every word.
5. A form, target file or direction that changes during a held read signs nothing and keeps the draft.
6. The strip is measured and pictured for the six cases of [two heights](#two-heights) in light and dark, and used with VoiceOver and with keys alone.
7. No limit, baseline or exception changed.

### E · Files that stay on the Mac

**"Answer a request with a file or folder that stays on this Mac"**

Row 134. The frozen app of 10A could do it, and the present app cannot. The missing part is a proof signed by the enrolled machine, bound to workspace, file, form and the owner's command. That is new authority code, so **E gets a security review of its own**, beside the usual review.

| Part | What changes | Files, in phase 2 |
| --- | --- | --- |
| Signer | The machine host hashes the chosen file inside the enrolled folder and signs the `owner_workspace` envelope for `attachment_reference_save`, for at most 60 seconds | New crate `checklist-cli-file-proof`, one call to it in `checklist-cli-host`, `Cargo.toml`, `Cargo.lock` |
| Choice | The Finder panel gets **Send a copy** and **Keep the file on this Mac**. A folder can only stay | New target `ChecklistFileReferences`, C's Finder panel in `ChecklistNeedsYouPlace` |
| Draft and answer | An answer file is a copy or a reference. One file question has only one of the two, as the server demands. References go out as `reference_refs` | `RequestDraft.swift`, `RequestAction.swift`, `RequestDesk` in `ChecklistNeedsYou`, `request-cases.json` |
| Relink | **Find the file again…** for a file that moved, with its expected revision | `ChecklistFileReferences` |
| Statement | "deploy.pub · 1 KB · stays on this Mac" | The strip in `ChecklistNeedsYou` |
| Build and tests | Two targets more | `Package.swift`, `affected_checks.py`, `Tests/ChecklistFileReferencesTests/**`, and new files in `Tests/ChecklistNeedsYouTests/` |

*Done when* a file and a folder can be chosen, answered and found again on the installed app, a changed, moved or foreign file and an old proof are refused, no local path reaches the page, a reply of the owner web or a log, and the security review has passed.

**Row 134 counts as passed only then.** Until E is done, the join is not done.

### Interfaces

**Between C and D.** Only D's module can give credit for a look, build arguments or send. Names may change, but not this split. `ChecklistNeedsYouPlace` alone sees the desk. The surface sees it through `NeedsYouDesk`, which has the same functions with values of `ChecklistSharedWeb`. The desk comes with D's second commit. Until then C builds the surfaces, the scope, the links and the switch, which do not need it.

```swift
@MainActor package final class RequestDesk {
    package static func of(_ client: ChecklistClient, _ target: RequestTarget) -> RequestDesk
    package var presentation: String { get }
    package var projection: DraftProjection { get }      // values and versions, files, saved, second texts
    package func edit(_ field: String, _ value: WatchValue, seen: Int) -> FieldVersion      // at once, not async
    package func attach(_ file: URL, to field: String) async throws
    package func remove(_ file: Int, from field: String, seen: Int) throws
    package func checkUpload(_ file: Int, in field: String) async throws
    package func look(at files: [Int])                   // opens D's viewer. Credit needs its witness
    package func flush() async throws
}
package struct RequestTarget: Codable, Hashable { project, request, review: OpaqueID? }   // C makes it from a link
package struct AnswerStrip: View { package init(session: AnswerSession) }                 // C's place puts it below the page
```

**Between A and B** it is the [new fields](#new-fields) and one function of `checklist-web-core`:

```text
requestState(detail, draft) →
  { form: "short" | "long",
    missing: [{ field_id, reason: "answer" | "file" | "look" | "note" }],
    actions: { answer, partial, clarification, cannot_do, snooze, unsnooze, cancel: null | reason },
    answers: [ … as in request-cases.json … ] }
```

**Between B and C** it is the [table of requests](#what-the-page-may-ask), the replies `held` and `saved`, and the projection of the draft.

### The join: CL-863

1. Pin the reviewed web build in `WebApp.sha256`.
2. Exercise every row of the function table on a scripted server, on both pages, row 134 included. A reviewer who wrote none of it ticks the rows.
3. Measure opening, memory and keyboard use beside the native page on the same Mac, one run at a time. Put worse numbers first.
4. Release in this order: edge, server, web, Mac. Each step works with the older others.
5. Native stays the default. The comparison and the choice of the default follow the route of CL-862, by an independent agent. The removal of the native page is CL-866 and has its own rule.

## Open points

| Point | Proposal | Who decides |
| --- | --- | --- |
| The answer of a short form is one press without a dialog | Keep. The strip shows all that is sent, waits 400 ms and takes one fresh press | Independent audit of D |
| One visible second in the viewer counts as looking | Keep, the time of Media review. Kinds that only Quick Look can draw need a press | Independent audit of D |
| The alert defect in the installed app | C and D repair it. When a release comes before them, repair it alone first: both IDs, and one read | Orchestrator |
| Heights of the strip are estimates, and no prototype was drawn | B and D start with pictures and get a UI review before the rest | Orchestrator |
