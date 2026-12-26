# Shared Needs You

The design of the Needs You page that the web, Mac and Windows share, what it reads, how the Mac app answers from it, and how the work is cut into tickets.

| | |
| --- | --- |
| Ticket | CL-899 "Design shared Needs You UI, host/read contract, and parallel ticket split (CL-863)", in CL-T170 "Pass 42 · One shared version for web and Mac" |
| Builds on | [Architecture and security rules](shared-mac-web.md) (CL-857), [design system](shared-ui-design.md) (CL-891), [function list](shared-mac-web-functions.md), and the decision strip of CL-861. Where this page differs from CL-857, CL-857 wins |
| Used by | CL-863 "Answer requests, approvals and reviews on a shared Needs You page on the Mac" and its [four tickets](#the-work-in-four-tickets) |
| Basis | Source at commit `5ca62b89`, read on 26 December 2026. Statements about present behavior come from the source. Nothing was run against the installed app or the live service |
| Status | A design. It changes no product code, removes no function and authorizes no release. CL-863 waits for the Go of CL-862 (STOP 2) |

Owner, 25 December 2026: "make sure the design is minimal, but beautiful, and minimizes clicks and is easy to use."
Owner, 6 December 2026: "I did want an improved more minimal look but I still wanted the old features. Never asked for any to be removed from the app."

## The design in seven decisions

1. **The question is the page.** Title, what the agent wants, the file, the answer. Everything else is one quiet line or one press away.
2. **A simple question takes one press.** With one question and a few choices, the choices are the buttons of the strip. Today the same answer takes three presses.
3. **One strip answers.** On the desktop, the native strip at the bottom is the only place that sends. The page never sends, signs or counts a file as seen.
4. **The app owns the words.** Every typed character goes to the draft of the Mac app at once. A page that reloads, crashes or changes loses nothing.
5. **Looking is one press.** Opening the verified file counts as looking at it. There is no second "Mark inspected".
6. **Each thing once.** No text stands in both the page and the strip. No ID, digest, revision or form number is visible. **Verification info** has them.
7. **No new route and no new right.** Two present replies get more fields. The browser keeps its four commands.

## What the source shows

These facts shape the design. Some are defects of today that the tickets below repair.

| # | Fact | Where | Consequence |
| --- | --- | --- | --- |
| 1 | **An alert cannot open its request.** The app asks the inbox for one item by `owner_inbox_id` with the kind `request` or `review`. The server accepts that name only for `approval` and answers 400 to the others. The app then says "This Needs You item is unavailable." The app's test uses a fake server that accepts it | [inbox_query.rs](../../server/crates/checklist-store-owner/src/inbox_query.rs) `view`, `OwnerInboxView.followLink`, `OwnerRestoreTests` | Links open through the request read, never through the inbox. Both pages get the repair |
| 2 | **No server record makes a key approval row.** The one exact approval read always answers 404, because "No trusted pending key/grant request producer exists". Enrollment uses the approval commands | `owner_inbox/mod.rs` `workspace` | The native approval sheet stays and keeps its place in the list. The shared page draws no approval |
| 3 | **The browser shows "No value" for an approval or a check.** The reply leaves out `result`, the explanation, the kind of response, and a custom answer when a text stands beside it | [forms.rs](../../server/crates/checklist-store-project-access/src/browser/rich/requests/forms.rs) `answers_text`, `inbox-view.js` `valueText` | The [read contract](#read-contract) adds them |
| 4 | **An owner review names its manifest but not its files.** Only the one attached target of a request can earn inspection credit. The server accepts exactly that file or none | [request_detail.rs](../../server/crates/checklist-store-owner/src/request_detail.rs) `review_target`, `validate_review_answer` | The page lists the submitted files as "Submitted files" and never says that they were checked |
| 5 | **The browser refuses every command on a protected request**, also Snooze and Cancel. Protected means that it has a target file, a target manifest or a review | `browser/owner/scope.rs` `check_request` | The browser offers no button there |
| 6 | **The embedded page belongs to one project.** Scope, event stream and file checks each hold one project ID. Needs You covers all projects | `DesktopProject`, `DesktopStream`, `DisplayedFiles` in `ChecklistSharedWeb` | The host needs a scope of several projects before the page can open |
| 7 | **The Mac page refuses a reply with an unknown field name** and goes back to Native with "Access to this project changed." | `DesktopProjection.allowed` | New fields never enter a reply that the installed Media review page reads. See [compatibility](#compatibility) |
| 8 | **Nobody can sign a local file reference.** The server accepts `attachment_reference_save` with a machine proof. No client makes that proof, and the present form offers only an uploaded copy | `workspace_files/proof.rs`, `RequestFileQuestion.answer` | Row 134 needs a new signer. See [row 134](#row-134-needs-its-own-ticket) |
| 9 | **The two lists use different rules.** The browser list leaves out four legacy kinds of request that the native list keeps. No current writer was found for those kinds | `requests.rs` `VISIBLE_REQUEST`, `workspace.sql` | For the owner, page, sidebar and Dock must use one rule |
| 10 | **The modules are full.** `ChecklistOwner` and `ChecklistTransport` have 5,000 lines each, `ChecklistMedia` 4,997, `ChecklistSharedWeb` 4,179. The limit is 5,000 | [Limits](../agents/code-quality-limits.md) | A move comes first. See [modules](#modules-on-the-mac) |

## The page

### Layout

Tokens, type, spacing, building blocks and the three layouts come from the [design system](shared-ui-design.md#design-tokens). This page adds no color, size or duration.

| Layout | Container | Panes |
| --- | --- | --- |
| Spacious | 73.3rem and wider | List 22rem · request |
| Compact | 48 to 73.3rem | List 18rem · request |
| Narrow | Under 48rem | One pane. The list, then the request with **Back** |

The text of a request is at most 44rem wide. The strip runs under both panes on the desktop and takes at most 40 percent of the window height. Its text then scrolls, and its buttons stay visible.

```text
 Needs You    [ Requests 2 | Your tickets 3 ]                          Shared | Native
 [ Search ]   Open  Snoozed 1  Answered  All     All projects ▾
┌───────────────────────────────┬──────────────────────────────────────────────────────┐
│ Which release date?           │ Which release date?                                  │
│ Example · EX-21 · 10 min      │ EX-21 Release checklist · Example · Painter          │
│ ◆ Blocks work                 │ ◆ Blocks work                                        │
│                               │                                                      │
│ Approve the new start page    │ Both days fit the plan. Friday leaves two more       │
│ Example · EX-18 · 2 h         │ days for tests.                                      │
│                               │                                                      │
│                               │ Earlier answers  1  ›                                │
├───────────────────────────────┴──────────────────────────────────────────────────────┤
│ Which release date?                                                              ⋯  │
│ [ Note                                                                            ]  │
│ [ 1 “Monday 4 January” ]  [ 2 “Friday 8 January” ]                       [ Snooze ]  │
└──────────────────────────────────────────────────────────────────────────────────────┘
```

### The list

- **Requests** and **Your tickets** are two segments with their counts. The count of Requests is the number of open requests, also while the list shows Snoozed or Answered.
- A row has the title in at most two lines, then project, ticket key and age. The requester stands on the request. An open row has no "Open" badge, because the filter says it.
- **Blocks work** is a filled diamond with the words, in `--change`. **Draft** in `--ink-2` marks a row with saved text that was not sent. Only the desktop knows drafts.
- The order is newest first, as in the browser today. The native list sorts by project and ID, which says nothing to a reader.
- A heading such as **Reviews** appears only when the page shows more than one kind.
- Search covers title, explanation, questions, notes and saved answers on the desktop, as the native search does. See [search](#search).
- More rows load on scrolling, 50 at a time.
- **Answered** ends with one quiet line on the desktop when this Mac has them: **Media decisions saved on this Mac…** It opens the present native list. Nothing else about media appears here.

**Your tickets** shows key, title and state of each open ticket that is assigned to the owner. A press opens the ticket: in the page in a browser, in the native Tickets view on the Mac until CL-864 replaces it.

### One request

From top to bottom. An empty part leaves no heading and no gap.

| Part | Content |
| --- | --- |
| Title | `h1` of the pane in the narrow layout, else `h2` |
| One quiet line | Ticket key and title as a link, project as a link, requester, age |
| State | Only when it says something: Blocks work, Snoozed, Answered with its date |
| Explanation | Text of the agent, as paragraphs. At most 65 characters in a line |
| Check | "Run this check": command, folder, expected result, reason, **Copy command** |
| File | The [exact file](#files) and its earlier versions |
| Submitted files | For a review: names of what was submitted, each opens. "These files are for reading. Your answer counts for the review as a whole." |
| Form | Only for a [long form](#short-and-long-forms), and always in a browser |
| Earlier answers | [Folded](#earlier-answers) while the request is open. Open when it is answered |

On the desktop the options of a short form stand only on the strip. The page does not repeat them.

### Short and long forms

A form is **short** when it has exactly one question, no requested file, and one of these:

- an approval or a check, or
- one choice with 1 to 8 options, each at most 60 characters, or
- a text answer.

Everything else is **long**: several questions, several choices, long option texts, or a requested file.

| | Short, desktop | Long, desktop | Browser, both |
| --- | --- | --- | --- |
| Where the owner answers | Strip only. No answer text comes from the web view | Fields in the page. Each change goes to the app's draft | Fields in the page |
| What sends | The option itself. **Send answer** for a text | **Send answer** on the strip | **Send answer** under the form |
| Presses for one choice | 1 | | 2, as today |

A choice that allows an own answer gets one more button, **Other answer…** It opens a field, and its own button sends the text.

Requests offer no Withdraw, because the service has none for an answer. So the browser keeps its two presses. On the desktop the [settle time](shared-ui-design.md#safe-speed) and the fresh press protect the single one, as they do for a take.

**A long form in the page.** Each question is a `fieldset` with its prompt. "Optional" stands beside an optional one, and nothing marks the usual required one. Choices are full-width rows of at least 24 px height, 44 px on touch. A single choice and an own answer exclude each other, as today. A missing answer is not marked in red while the owner works. The strip says what is missing, and a press on that line moves the focus there.

### Files

| Need | Page | App |
| --- | --- | --- |
| See the file of the request | Picture on `--matte` or `--well` by the [backdrop rule](shared-ui-design.md#backdrops-for-pictures), else name and size | Serves verified bytes through a handle |
| Look at it | A press, or `Space` on the focused file | Opens the verified original in the native viewer. **This is the look that counts** |
| Compare with an earlier version | **Compare** shows both side by side at the same size and names them "Now" and "Before" | **Compare** in the viewer: both originals, or one common clock for frames |
| Frames and sprite sheets | A still or a moving GIF | The present frame view: grid, play, pause, speed, scrub |
| A file that is gone | "This earlier file was not kept." with its date | |
| A format that the page cannot draw | Name, size and **Look at the file** | Viewer |

- An earlier version is for comparison and never earns credit.
- In the browser, **Look at the file** opens the page's own inspector. It gives no credit, because the browser cannot answer such a request.
- The strip names the file and says "Looked at", with the check mark. While the file is open, the strip waits: its window is not in front.

**Requested files.** Each file question has its prompt, **Choose file…**, and the chosen files with **Remove**. With `optional_explanation` a file gets one text field. The page asks, and the app opens the Finder panel, uploads, checks and keeps the file in the draft. An upload without an answer shows "Not certain that this file arrived" and **Check again**. A question that accepts only a folder says "This needs a folder. An uploaded copy cannot hold one." until [row 134](#row-134-needs-its-own-ticket) is done.

### Earlier answers

Each answer says what happened, with the words of the form that it answered:

```text
 Answered · 24 December, 9:10 AM
 Which release date?      Friday 8 January
 Note                     Keep Thursday free.
 Files                    plan.pdf
 Painter · Acknowledged
```

- The first line is **Answered**, **Part of an answer**, **Question to the agent** or **Cannot do**.
- Delivery is one line for each recipient, with the four present words: Saved for pickup, Queued, Acknowledged, Delivery unavailable. They mean different things and are never merged. Today they need two presses. When one answer has more than three recipients, the line shows the first three and "and 4 more".
- "Acknowledged" stands only for a recorded acknowledgment.
- An answer whose form is not retained shows the texts without a prompt and says "The question of this answer was not kept." It never borrows the labels of another form.

### The strip

The strip is native, outside the web view, and is never covered. It draws from the app's own read and the app's own draft.

| Place | Content |
| --- | --- |
| Title | The request. It is the neutral place that takes automatic focus |
| Why not yet | One line, only while something is missing: "Look at “start-page.png” first." or "Still to answer: “Backup window”." |
| Your answer | Long forms only: each answer in the owner's words, as "Region “Europe” · Size “Small” · 1 file". When a part is out of sight, **More answer text** stands below it, and VoiceOver reads it |
| Note | One field, up to four lines, then it scrolls with **More note text** |
| Buttons | By state, see below |
| ⋯ | Send part…, Ask a question…, Cannot do…, Cancel request…, Go on to the next request, Single-key shortcuts, Verification info |

| What the owner has done | Filled button | Quiet buttons |
| --- | --- | --- |
| Nothing yet, a file is waiting | **Look at the file** | Snooze |
| Nothing yet, short choice | None. The options are equal | The options, Snooze |
| Nothing yet, approval | None | Approve, Changes requested, Decline, Not checked, Snooze |
| Only a note | None | The options, **Ask a question**, **Cannot do**, Snooze |
| Part of a long form | None | **Send part**, Snooze |
| All that is required | **Send answer** | Snooze |
| The request is snoozed | As above | **Back to open** instead of Snooze |

- **An option says what the agent wrote and that the agent wrote it:** a number and the text in quotation marks, 1 “Friday 8 January”. Buttons with a meaning for Checklist have fixed words: Approve, Changes requested, Decline, Not checked, Pass, Fail. So a text of an agent cannot pass for a command.
- **Not checked** needs a reason. Without one, the press moves to the note and says "Write why, then press Not checked again."
- **An entry of ⋯ never sends.** It only shows its button and what it needs. A fresh press on that button sends. **Cancel request…** shows a reason field and **Cancel this request**.
- **What the press will do** stands on the strip only when it is not the usual end: "The request stays open." for a part, a question, Cannot do and Not checked.
- **After an answer** the page goes on to the next open request, and the strip says "Sending…" and then "Answered · Which release date?" for eight seconds, longer under the pointer or with focus. After the last one the page says "Nothing needs you." **Go on to the next request** can be turned off.
- **After a part** the request stays and the strip says "Part sent. Still to answer: “Backup window”."
- **A refusal** never moves the page. It says what is wrong and keeps every word.
- **No reply:** "It is not certain that this answer arrived." with **Check receipt**. **Retry original** appears only when the service says that it holds no such command and the form is unchanged.
- **A notice without a ticket**, such as a container conflict, has only **Snooze** and **Cancel request…**

A browser has no strip. A request that it may answer has its form and buttons in the page. For a protected one it says once: "Answer this in the Checklist desktop app."

### When the request changes

The agent can revise a form, or the file under review can change, while the owner writes.

1. The app stops accepting presses at once. The strip says "The agent changed this request. Nothing was sent."
2. The page keeps showing what the owner was reading. Nothing moves under the pointer.
3. **Show the new version** is the one filled button. It keeps texts of unchanged questions and the note. Choices, files and looks start again, because they belong to the old version.
4. A dropped choice stays readable: "Before: Friday 8 January", beside its question.
5. The old draft is kept under the old form, as `RequestDraft.reconciled` and the draft scope do today.

A partial answer does not count as a change of the form, so it never starts this.

### Backup warning

The present card **Backup needs attention** stays native and stays above the page in both modes. It keeps its links to the ticket, request or note, **Open Storage settings** and **Dismiss backup alert…** A link to a request opens the shared page at that request. The browser shows no backup state, as its [read contract](web-client.md#milestone-2--scoped-read-projections-and-web-workspace) says.

### Words for empty and broken states

| Situation | Text | Action |
| --- | --- | --- |
| Nothing open | "Nothing needs you." | |
| No match | "No request matches “date”." | Clear search |
| No tickets | "No ticket is assigned to you." | |
| The request is gone | "This request is no longer available." A saved draft or an uncertain answer stays below it | Next request |
| Opened from an alert, answered since | The request with its answer | |
| A read fails | The last good page stays, with "Not up to date" | Try now |
| Access ends | Texts, files and the strip are cleared at once | |
| The page fails to start or stops | The app shows Native with the reason and the same request | |

## Keys, clicks and access

### Keys

| Key | Action | Where |
| --- | --- | --- |
| `⌘F` | Search the list. In a browser the key stays the browser's own, and `/` does it | Desktop |
| `↓` `↑` | Next or previous request | List, strip |
| `Return` | Open the request. On a strip button: press it | List, strip |
| `Space` | Look at the focused file. On a strip button: press it | Page, strip |
| `1` to `8` | Move to that option | Strip |
| `N` | Move to the note | Strip |
| `⌘Return` | From any field: move to the button that sends | Desktop. In a browser `⌘Return` or `Ctrl+Return` sends, as a press on **Send answer** does |
| `⌘[`, `Esc` | Back to the list | Page |
| `⌘R` | Refresh | Page |
| `?` | List of keys | Page |

- Single keys rest while a text field has the focus, and one setting turns them off.
- **`⌘Return` moves and does not send**, as CL-861 decided. Then `Return` sends. Today it is `⌘Return` and `Return` in the dialog, so the count is the same.
- `⌘2` opens Needs You, as today.

### Click budget

Counted from the present Mac code. Typing is the same in both columns.

| Task | Mac app today | Shared on the Mac |
| --- | --- | --- |
| Answer one choice | 3: option, Send, confirm | **1** |
| Approve after looking at the file | 5: open, mark, choose, send, confirm | **3**: look, close, Approve |
| Fill four choices and send | 6 | **5** |
| Ask a question back | 3: menu, entry, confirm | **1** |
| Snooze | 3 | **1** |
| Cancel a request | 3 | 3, on purpose |
| Compare a file with its earlier version | 5 | **1** |
| See who received an old answer | 2 | **0** |
| Open the request of an alert | Not possible, see [fact 1](#what-the-source-shows) | **1** |
| Open one of Your tickets | 2 | 2 |

### Accessibility

The [rules of the design system](shared-ui-design.md#accessibility) apply. This page adds:

| Topic | Rule |
| --- | --- |
| Regions | `main` "Needs You", `region` "Request" and, on the desktop, the strip as "Answer to …" |
| List | A list of buttons. The open one has `aria-current="true"`. Its name is the title, then "blocks work", project, ticket |
| Form | `fieldset` and `legend` for each question. A hint is tied with `aria-describedby` |
| Strip buttons | The whole meaning: "Answer: Friday 8 January. Closes the request." A button that cannot act stays reachable and says why |
| Live region | One polite region, results only: "Answered. Next: Approve the new start page." |
| Focus | After an answer it goes to the title on the strip, never to a button. Closing the viewer returns it to the file |
| Contrast | Text at least 4.5:1, borders at least 3:1. In a **selected** row the second line uses `--ink-2`, because `--ink-3` has only 4.43 on `--accent-soft` in dark mode |
| Text size | 200 percent browser zoom and 180 percent app text without lost function or sideways scrolling |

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
| `--edge`, borders | 3.22 | 3.02 |

### Web, Mac and Windows

| | Web | Mac | Windows, later |
| --- | --- | --- | --- |
| List, request, earlier answers, Your tickets | Page | The same page | The same page |
| Answer | Form in the page, unprotected requests only | Native strip | Off until its own audit passes |
| Drafts | Page memory, as today | App, encrypted store of the paired client | Host |
| Look with credit | None | Native viewer | Native viewer |
| Finder or Explorer, clipboard of files, alerts, badge | None | App | Host |
| Copy command | Browser clipboard after a press | App writes its own copy of the text | Host |

The page asks the host what it can do and never looks at a platform name.

## Every function has a place

The rows are those of the [function list](shared-mac-web-functions.md#requests-conversations-work-and-review). N means that the native part does it. **None is removed.**

| Row | Function | Place on the shared page | Ticket |
| --- | --- | --- | --- |
| 126 | Requests, Snoozed, drill-down | Segment **Requests**, filters Open, Snoozed, Answered and All, search | B |
| 127 | Your Tickets and the attention count | Segment **Your tickets** with its count | B |
| 128 | Dock badge and its preference | Native, unchanged (N). A press on an alert opens the exact request on the shared page | C |
| 129 | Instructions, fixed and own answers, text, partial | Request, short or long form, **Send part** | B, D |
| 130 | Answer shortcut, drafts, changed form | `⌘Return`, draft in the app, [Show the new version](#when-the-request-changes) (N) | D |
| 131 | Clarify, cannot do, snooze, cancel, receipt | Strip (N). In a browser under the form | B, D |
| 132 | Earlier answers, original labels, delivery | [Earlier answers](#earlier-answers) | A, B |
| 133 | Finder upload, removal, explanation | Long form, **Choose file…** (N) | B, C, D |
| 134 | Copy or reference, relink | Copy: **Choose file…**. Reference and relink: [own ticket](#row-134-needs-its-own-ticket) (N) | C, E |
| 135 | Copy command | **Copy command** beside the command (N on the Mac) | B, C |
| 136 | Comparison, earlier versions, Quick Look, looked at | [Files](#files), native viewer (N) | A, B, D |
| 137 | Frames and sprite sheets | Native viewer (N) | D |
| 138 | Owner verification, exact review answer | Request with its submitted files, strip (N) | A, B, D |
| 191 | Backup card, links, dismiss | Native card above the page (N) | C |

Rows of the later changes under ["Browser, requests and approvals"](shared-mac-web-functions.md#browser-requests-and-approvals):

| Function | Place |
| --- | --- |
| Reasons for missing files and looks, and for each action that is not possible | Line "why not yet" and the strip buttons |
| Clear only what was sent, keep a snoozed draft, say what remains | Receipt of a part |
| Close an item that left its filter, keep an uncertain action | The page goes on. The uncertain answer stays on the strip and in the list |
| Approve a device key or a grant, keep the pairing receipt | The present native sheet. The list keeps a place for its row (N) |
| Retry or discard an uncertain request in the browser | Unchanged |

**Approvals that sign a text of the project.** No row of that kind reaches Needs You today. A question that asks for approval of a file, for example a rule text, is an ordinary request with a target file, and the strip signs it after the look. The approval of a project's media context stays a native sheet of Media review.

### Row 134 needs its own ticket

The frozen app of 10A could answer with a file that stays on the Mac. The present app cannot, and the parity report called this "server ready". The missing part is a proof signed by the enrolled machine, bound to the workspace, the file and the owner's command. That is new authority code in the machine host and in the bundled CLI, and it needs a security review of its own. It is not part of a page.

So the shared page offers what works today, an uploaded copy, and says nothing about references. Ticket E adds **Keep the file on this Mac** to the Finder panel and **Find the file again…** to a moved file. It also makes folder questions answerable. Nothing on the page has to change for that.

## Read contract

### Reads

The browser calls these paths through the gateway. The Mac page uses the same paths behind `/v1/owner/web`. The strip never uses either: it reads the native routes.

| Need | Path | Right | State |
| --- | --- | --- | --- |
| List, search, counts | `GET /v1/workspace?surface=requests` with `project_id`, `owner_inbox_status`, `text`, `limit`, `cursor` | `needs_you_read` | Exists. More fields |
| One request | `GET /v1/projects/{p}/requests/{r}` | `needs_you_read` | Exists. More fields |
| Your tickets | `GET /v1/tickets` with one fixed `filter`, `facets=none`, `limit`, `cursor` | `tickets_read` | Exists. No change |
| Bytes of a file | `GET /v1/web/projects/{p}/tickets/{t}/attachments/{a}/{original or preview}` with exact version and digest | `ticket_detail_read`, `media_read` | Exists. A test must prove it for a replaced version |
| Live changes | `GET /v1/events`, classes `needs_you` and `history` | `events_read` | Exists. No change. On `history` the page reads only the open request again, for its delivery, and never the list |
| Backup attention | `GET /v1/queries/storage_status` | Owner only | Native card. Never on the page |
| Delivery of one answer | `GET /v1/projects/{p}/messages/{m}/deliveries` | Owner only | Native. The page gets it with the request |
| Form, revision and file for signing | `GET /v1/projects/{p}/requests/{r}`, `GET /v1/projects/{p}/review-requests/{v}/context` | Owner only | Native. Strip and desk only |

**No path and no query name is new.** So the allow list of the web edge, the gateway's routes and the Fleet template do not change, and `edge.test.js` proves it.

**The fixed filter** of Your tickets is the one that the Mac app sends today: surface `tickets`, all states, assigned to `human`. That surface already leaves out done, canceled and archived tickets, so `counts.matched` is the count. The Dock uses `human_task_count`, which another statement computes. Ticket A tests both on a fixture with each spelling of the assignment. If they differ, both use one expression.

### New fields

All are optional, and an absent field means that an older server answered. New records stand in a new file `requests.rs` beside the present browser records. Counts, revisions, versions and sizes are decimal strings.

```rust
// RequestSummary, only in rows of the request list and in a request
purpose: Option<String>,            // question, review, notice
task_key: Option<String>, requester: Option<String>,

// RequestField
command: Option<RequestCommand>, explains_file: Option<bool>,

// RequestDetail
form_identity: Option<String>,      // binds the browser's answer to the exact form
task_title: Option<String>, command: Option<RequestCommand>, actions: Option<Vec<String>>,
files: Option<Vec<RequestFile>>, earlier_files: Option<Vec<RequestFile>>, submitted: Option<SubmittedFiles>,

// Answer
action: Option<String>, complete: Option<bool>, explanation: Option<String>, form_kept: Option<bool>,
delivery: Option<AnswerDelivery>,

// AnswerValue
label: Option<String>, result: Option<String>, choices: Option<Vec<Choice>>, custom_text: Option<String>,

record!(RequestCommand { text: String, folder: Option<String>, expected: Option<String>, reason: Option<String> });
record!(RequestFile { attachment_id: String, task_id: String, name: String, version: Option<String>, sha256: Option<String>,
    size: Option<String>, media_type: Option<String>, kept: bool, form_revision: Option<String>, recorded_at: Option<String> });
record!(SubmittedFiles { total: String, files: Vec<RequestFile> });
record!(AnswerDelivery { state: String, recipients: Vec<AnswerRecipient>, more: String });
record!(AnswerRecipient { name: Option<String>, state: String });
```

| Field | Source and rule |
| --- | --- |
| `purpose` | `review` when an open review request is bound, `notice` without a ticket, else `question` |
| `task_key`, `task_title` | The visible ticket. `null` when the reader has no `tickets_read`, or the ticket is in the Trash |
| `requester` | `requester_label`, at most 120 characters |
| `command` | The form's `command`. `text` at most 16,000 characters. `folder` only for the owner, `null` for a browser, because a browser never gets a host path |
| `actions` | `owner_actions` of the native read for the owner. For a browser, the same list without what it cannot do: empty for a protected request |
| `files` | The one target that `attachment.sql` proves |
| `earlier_files` | `retained_inspection`, at most 50. `kept: false` has no version and no digest |
| `submitted` | First 50 files of the bound manifest through `manifest_page`, with the total. "and 12 more on the ticket" links there |
| `answers[]` | `payload.action`, `complete`, `explanation`, `answers[].result`, `custom_text`. `label` and `choices` come from the form with the **same revision and identity**, else they are absent and `form_kept` is false |
| `delivery` | From the message that `response_continuations.sql` proves for that answer. For the newest 50 answers, at most 20 recipients each and `more`. A name only with `agents_read` |

Files need `ticket_detail_read`. Without it `files`, `earlier_files` and `submitted` are absent, and the page says "Your access does not include the files of this ticket."

**Left out on every host:** `direction_cursor`, manifest IDs and digests of a review, `requester_session_id`, message and delivery IDs, proof IDs, sessions, object keys, `reference_refs` with their local locators. The strip reads what it signs by itself.

`decodeRequestDetail` checks the new parts: at most 50 files in each list, digests and versions well formed, known words for `purpose`, `action`, `result` and `state`, recipients at most 20, and `choices` only for a choice. A reply that breaks a rule is refused whole.

### One rule for the count

For the owner audience, the list uses the same rule as `workspace.sql`: no legacy kind is hidden, and a request of an archived project is not open. For a browser reader the present exclusion of installation matters stays. A test puts one request of each kind and state into one store and expects the same number in the native inbox, the page and the Dock source.

### Search

The browser searches title, explanation, ticket and requester. The native search also covers questions, notes and saved answers. The shared page needs the wider one, so that no answer is harder to find than today. The list statement takes the condition of `request_search.sql` for both audiences, and only over projects that the reader may read. Notes count only when they are visible to the owner.

### Compatibility

| Case | Result |
| --- | --- |
| New page, old server | New fields are absent. The page shows what it shows today. The desktop offers Native for this page |
| Old browser page, new server | The decoder drops what it does not know |
| **Mac app of an earlier release, new server** | Its shared Media review page refuses unknown names. So `purpose`, `task_key` and `requester` are **never written on media rows**, and no other reply that this page reads changes. A test compares the media list byte for byte with the reply before the change |

### Budgets

| Read | Statements | Bytes | Time on the heavy fixture |
| --- | --- | --- | --- |
| List, 50 rows | Fence, grants and one statement, as today | At most 4 MiB, 25 rows by default in a browser | p95 at most 250 ms |
| One request | At most 11 beside the session check, whatever it contains: grants 1, request 1, answers 1, file names 1, target 1, earlier forms 1, earlier files 1, manifest 1, submitted files 1, continuations 1, deliveries 1 | At most 4 MiB. Lists are cut by the limits above, never by dropping an answer in silence | p95 at most 250 ms |
| Your tickets, 50 rows | As today with `facets=none` | At most 4 MiB | As today |

- The heavy fixture has 30 questions with 100 options, 30 file questions, 50 answers with 20 recipients, 50 earlier files and a manifest of 200 files. A test counts the statements for the smallest and the largest request and expects the same number.
- 250 ms is the gate that the Media review reads had to meet in CL-893. It is a limit and not a measurement of this page.
- Each statement is in the catalog and passes the [SQL plan guard](../agents/code-quality-limits.md#sql-plan-build-guard-cl-691). Add nothing to the allow list. **No migration is expected.** If the guard asks for an index, plan it as its own ticket.
- The request read has no validator, as today. Refresh and live changes read it again.
- The new projection is a crate of its own, `checklist-store-request-browser`, because `checklist-store-project-access` is full. `forms.rs` and the request detail move there. The crate map in [architecture](architecture.md#workspace-and-crate-boundaries) changes with it.

### What the browser may do

The browser sends exactly `human_request_answer`, `human_request_snooze`, `human_request_cancel` and `message_send`. This page adds none.

**Send part**, **Ask a question** and **Cannot do** are values of `human_request_answer` that the server accepts from a browser today, under the same grant and only for unprotected requests. The present page offers no button for them. Row 129 of the function list names the missing partial answer as a gap. The reviewer of ticket B confirms on the real gateway that the four names in `BrowserAction`, the gateway, the service and the owner policy did not change.

The browser never answers a protected request or one with a requested file. It gets no draft store, no look with credit, no strip and no backup state.

## Mac host contract

### Several pages, several projects

`DesktopHost` keeps its rules: one signed bundle, one main document, one view generation, increasing request numbers, closed operations, no network, no page command that signs. What belongs to Media review moves behind one interface, the **surface** of a page:

| A surface says | Media review | Needs You |
| --- | --- | --- |
| Projects | One | All that the window shows, at most 2,048 |
| Start | Project, tab, round, item | List, or one request |
| Reads | The present media reads | The three reads of this page, with the exact filter for Your tickets |
| Field names of replies | The present list | The list of this contract |
| Files | Displayed rounds and examples | `files`, `earlier_files` and `submitted` of the displayed request |
| Operations | The present media ones | The table below |
| Changes that matter | `changesMedia` | Requests, messages, tickets, attachments, projects |

- A reply with a row of a project outside the scope is refused whole.
- When one project is revoked, its rows, files and strip go at once, and the list starts again. The page stays for the others. When the last one is revoked, the page closes.
- A browser link such as `#surface=inbox` never chooses the scope. The host does.
- CL-864 needs the same interface, so it builds on this one and does not make a second.

### What the page may ask

Every request carries the view, its number and only these fields. The host resolves all of them against the reply that it delivered to this view. Unknown kinds or fields are refused.

| Kind | Fields | What the host does |
| --- | --- | --- |
| `request_selection` | `project_id`, `request_id`, `revision`, `form_revision` | Reads the request itself and draws the strip |
| `deselect` | | Clears the strip |
| `draft_edit` | `project_id`, `request_id`, `draft_version`, `field_id`, `value` | Checks the value against the form, saves it, then replies with the new version |
| `choose_file`, `remove_file`, `check_file` | `project_id`, `request_id`, `field_id`, and the view's number of the file | Opens Finder, removes the file from the draft, or asks for the receipt of the upload |
| `look`, `compare` | `project_id`, `request_id`, and the view's number of one or two files | Opens the native viewer. A `look` from the page has the same effect as **Look at the file** |
| `copy_command` | `project_id`, `request_id`, `field_id` or empty | Puts **its own** copy of the text on the pasteboard |
| `open_ticket`, `open_project` | `project_id`, `task_id` | Native navigation |
| `native_sheet` | `approval` or `media_receipts` | Opens the present native view |
| `place` | At most 8,000 bytes, as [today](web-client.md#the-place-after-a-dropped-connection) | Keeps list, filter, request and scroll position. Never the search text or an answer |

- One field of a request has at most 8,192 bytes today. `draft_edit.value` gets its own limit of 65,536 bytes, because a text answer may have 16,000.
- The host sends the page one projection of the draft: `{request_id, version, values, files, saved, changed}`. The page draws it. It never writes over a newer version: an edit with an old `draft_version` is refused and the page redraws.
- No kind sends, snoozes, cancels, retries or acknowledges. There is no such kind, so a hostile page has nothing to call.
- The app may ask the page for five things: `refresh`, `move`, `select` a request, `find`, and `show_field` for a missing answer. None of them decides anything.

### Drafts

| Rule | How |
| --- | --- |
| One owner | The encrypted draft store of the paired client, with the present scope: project, and a digest over request, form revision, form identity, review and target files |
| One desk | `RequestDesk`, one for each request in all windows, as `MediaRoundDesk` is for a round. The shared strip and the native page use the same one, so a word typed in one stands in the other |
| When it is saved | Before the reply to `draft_edit`. The page says "Not saved" only when that failed. It says nothing when all is well |
| What survives | Reload, crash of the page, switch to Native, a dropped connection, a restart of the app |
| Pace | The page sends an edit at most 300 ms after a key, and at once when a field loses the focus. The app flushes before it quits. A crash of the whole app can lose only what was typed in that moment |
| After sending | Only what was sent is cleared. An upload that waits for its receipt stays |
| After revocation | The draft is not shown. The store keeps or removes it by its present rules |

### Alerts, badge and links

The Dock badge, its preference, the permission and the alerts stay native, and their counts keep their present reads. A press on an alert, a backup link or a note link calls `openInbox` with project, kind and ID.

- The target opens through the **request read**, with Shared and with Native. An alert of the kind `review` carries the ID of the review. The app takes the `request_id` from the inbox row of that review.
- The page opens at that request. Search and filter are set aside for this visit. When the request was answered since, it shows the answer.
- A window that has no page yet passes the target as the start of the surface. A running page gets it as `select`, like the round of Media review.
- A project that this window may not read gives "This request is no longer available." and no name.

### Switch and fallback

Needs You gets its own **Shared | Native** switch, remembered for each window under its own key. **Native is the default.** With every switch on Native the app makes no web view. Both pages show the same request after a switch. Failures return to Native with the reason, as [Media review does](ui.md#shared-media-review).

`⌘F` goes to the search field of the list through one page call, `find`. Media review keeps its own Find bar.

## Security of an answer

All seven rules and the 23 cases of the [test contract](shared-mac-web.md#test-contract-for-a-decision-on-a-shared-page) apply. The strip uses the same `StripGuard`, `StripInput`, `DecisionButton` and `StripVisibility` as Media review. **They are moved, not copied.** The table says what each rule means for an answer.

| Rule | For an answer | Refuse, and prove by this fault |
| --- | --- | --- |
| 1 · Intent only | The page names a row and edits a draft. The app builds method, arguments and command ID from its own read and its own draft | A message with `answers`, a method or a command ID. *Fault:* let the page's copy of the draft reach the arguments |
| 1 · What is seen is signed | The strip shows every answer, the note and the number of files in native text. Hidden text always shows **More answer text** or **More note text** | A 4,000-character answer whose last line differs. *Fault:* compare only the visible part |
| 2 · Exact form | Pinned at the press: installation, project, request, revision, form revision and identity, review request and its revision, manifest and digest, ticket revision, direction cursor, target file with version and digest, draft version and bytes | Change each one alone during a held read. Nothing is signed, and the draft stays. *Fault:* skip one comparison in turn |
| 2 · Two requests with one title | Project and request ID are part of the pin. The strip names the ticket when two open titles are equal | Swap to the request of the same name in another project. *Fault:* compare titles |
| 3 · Real look | Credit comes only from the native viewer, after version, size and digest were verified, for exactly the target of the present form. An earlier version, a submitted file, the picture in the page and a page message give none | A `look` that fails to open, a wrong digest, an earlier version, a revised target. *Fault:* mark at the request instead of at the presentation |
| 3 · Visible strip | The whole strip is unobscured in the front window from settling to release | A sheet, viewer, menu or other window over it. *Fault:* trust the window's visibility bit |
| 4 · 400 ms | Nothing on the strip changed for 400 ms before the press began, and every key and button was released | 399 ms, a held key, an option that changed its text or number, a changed button row, a live update. *Fault:* drop the settle check |
| 4 · 500 ms | Press and use lie within 500 ms, on one control. A second click of a double click never counts, also on the next request | 501 ms, a double click over the move to the next request. *Fault:* reset the click history on a new request |
| 4 · No borrowed press | No focus on a button by the app. Scripts, posted messages and synthetic events do not press. A menu entry only shows its button | Script events in the page, `performClick`, a click on ⋯ that ends on a button. *Fault:* use the button's target and action |
| 5 · One press, one answer | The desk reserves the request before the first wait. A second window, the native page or a second press joins or is refused | Two windows at once. *Fault:* reserve after the wait |
| 5 · Lost reply | The same command ID is checked, also after a restart. No update sends by itself | Reply lost after commit. *Fault:* make a new ID on reload |
| 6 · Text is text | Titles, prompts, options, file names and names of agents are plain text without direction marks. Agent text stands in quotation marks on the strip | An option "Cancel request", a file name with markup, a title with direction marks. *Fault:* draw an option without marks |
| 6 · Secrets | No token, cursor, proof, session ID, local path or upload address reaches the page, a log or an error | Canaries in every field and refusal. *Fault:* pass a refusal body on |
| 7 · Browser | Four commands, unprotected requests only | A browser with all grants tries a protected answer, a file and a snooze of a protected request. *Fault:* add a fifth name |

- An option of a short form is signed by its ID. The press pins the ID **and** the text that the button showed.
- **Rest risk,** as in CL-857: a local program with the Accessibility permission of macOS can press like assistive technology. This gate protects against the page and not against such a program.
- **Verification info** in the ⋯ menu shows request, revision, form, review and target digest in full.

**The same arguments on both pages.** Shared and Native use one desk and one `OwnerRequest.action`. The table is the common test set of all tickets, stored once as `apps/macos/Tests/Shared/request-cases.json`:

| Case | Method | What stands beside the pinned fields |
| --- | --- | --- |
| Text, single choice, own answer, several choices | `human_request_answer` | `response: answered`, `answers` with `text`, or `option_ids` in byte order and `custom_text` |
| Approval, check | The same | `answers[].result` |
| Complete answer to a request with a target | The same | Also `inspected_evidence` with attachment, version and digest |
| Not checked | The same | `result: not_checked` and `explanation`. No `inspected_evidence` |
| File | The same | `files[].object_refs`, and `explanation` when asked |
| Part | The same | `partial: true` |
| Question, cannot do | The same | `response: clarification` or `cannot_do`, and `explanation` |
| Snooze, back to open | `human_request_snooze` | `snoozed` true or false |
| Cancel | `human_request_cancel` | `reason` |

## Modules on the Mac

New Swift goes into new targets. `ChecklistOwner` stays under 5,000 lines and loses about a third.

| Target | Content | Lines |
| --- | --- | --- |
| `ChecklistTrustedControls`, new | Moved: `DecisionButton`, `StripInput`, `StripVisibility`, `StripInk` | 458 moved |
| `ChecklistNeedsYou`, new | Moved from `ChecklistOwner`: the native inbox, request, approval and answer files, 12 in all. New: `RequestDesk`, answer strip, changed-form handling | 1,842 moved, about 1,500 new |
| `ChecklistSharedWeb` | Surfaces, scope of several projects, Needs You surface, files, copy, page. Loses the strip controls | 4,179 − 458, about 1,100 new |
| `ChecklistOwner` | Media decisions, notes, inspection view | 5,000 − 1,842 = 3,158 |
| `ChecklistEvidence` | Gains the file hash that upload and media intake share | 1,585, about 20 moved |

`ChecklistTrustedControls` is used by `ChecklistNeedsYou` and `ChecklistSharedWeb`. `ChecklistNeedsYou` uses `ChecklistOwner`, `ChecklistEvidence`, `ChecklistStyle` and `ChecklistTransport`. `ChecklistSharedWeb` uses `ChecklistNeedsYou`. The app uses all. No arrow points back.

If `ChecklistSharedWeb` would pass 5,000 lines, its Media review files (`DisplayedMedia`, `MediaRead`, `MediaSheet`, `MediaPage`) move to a target of their own.

## The work in four tickets

CL-863 stays the parent. It keeps its seven acceptance items and becomes the **join**: it brings the four results together, runs the function list and the measurements, and adds no function. All four children need the Go of CL-862.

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

Needs You should need less than a third of that source, for three reasons. It extends two reads and adds no route. Host, strip controls and bundle exist. And of the 2,469 lines in `NeedsYou/`, only 1,317 belong to this page. The rest is for media decisions and notes.

| Ticket | Source | Tests | Nearest measured ticket |
| --- | --- | --- | --- |
| A · Reads | 1,100 | 1,200 | CL-893, two reads instead of seven |
| B · Page | 1,500 | 1,300 | CL-860, without rounds, takes and directions |
| C · Mac host | 1,100 | 900 | CL-859 and CL-895 |
| D · Desk and strip | 1,500, and 2,300 moved | 1,700 | CL-861, with a form and drafts |
| **Sum** | **5,200** | **5,100** | |

These are planning figures, made by comparison. They can be wrong by half or double. Each ticket records its real numbers.

### A · Server

**"Give the shared Needs You page the files, original labels and delivery of a request"**

*Owns* `server/**`, [api.md](api.md), [web-client.md](web-client.md), [architecture.md](architecture.md), `apps/macos/Tests/Shared/request-cases.json`.

*Does* the [read contract](#read-contract): new fields, one count rule, the wider search, the new crate, decoders, budgets. In `checklist-web-core` it also puts the form rules once, as `requestState(detail, draft)`: short or long, what is missing, which actions are possible and why not, and the answer values. The browser page uses it. The Mac compares its own rule with the same cases.

*First commit:* the records with their decoders and the cases file, so that B and D can test against them.

*Done when*
1. An approval, a check, an own answer, an explanation and a part each show their value and the labels of their own form.
2. A replaced form never lends its labels, and a missing one says so.
3. The count is the same in the native inbox, the owner's list and the Dock source for every kind and state.
4. The media list is byte for byte the same as before.
5. The largest request takes the same number of statements as the smallest, at most 11, and meets the time gate. `sql_plans` passes with no new allow-list entry.
6. Without `ticket_detail_read` no file name leaves the server, and without `agents_read` no agent name does. No reply has a host path for a browser.

### B · Page

**"Draw Needs You as one minimal page: list, Your tickets, one request, its form and earlier answers"**

*Owns* `apps/web/**`.

*Does* [the page](#the-page) with keys and accessibility, in new modules beside the present ones, each at most 270 code lines. `inbox-view.js` goes, and its media part moves to a module of its own. The page asks for each capability and works without a host. Its new requests to the app are the [table above](#what-the-page-may-ask), tested against a scripted host.

*Done when*
1. Every row of [the function table](#every-function-has-a-place) that names B works in Chromium and WebKit at 1,280, 1,100, 900, 375 and 320 px, light and dark, and at 180 percent text.
2. No ID, digest, revision or form number is visible outside Verification info, and no text stands twice. A test searches the drawn page for the IDs of the fixture.
3. Each text pair has at least 4.5:1, measured on the drawn page.
4. The page passes the real server chain and the real edge without a new address.
5. The browser's four commands are unchanged, and a lost reply keeps its exact Retry or Discard.
6. An old server without the new fields still gives a usable page.
7. Media review passes all its present tests.

### C · Mac host

**"Open the shared Needs You page in the Mac app, with file choice, copy, alerts and its own switch"**

*Owns* `apps/macos/Sources/ChecklistSharedWeb/**`, `apps/macos/Sources/ChecklistApp/App/**`, `apps/macos/Tests/ChecklistSharedWebTests/**`, `apps/macos/Tests/ChecklistNeedsYouTests/Page/**`.

*Does* the [host contract](#mac-host-contract): surfaces, several projects, the closed table of requests, file handles, Finder panel, pasteboard, switch, fallback, `⌘F`, alerts and links for both pages. For drafts, uploads and the viewer it calls [D's desk](#between-c-and-d). The backup card stays where it is.

*Starts* after D's first commit, the pure move.

*Done when*
1. An alert, a backup link and a Dock visit open the exact request, on the shared and on the native page, against a **real** server and not only a fake one.
2. Media review behaves as before, with its present tests and with the switch of Needs You on and off.
3. A row, file or change of a project outside the scope is refused. Revoking one project clears its data and keeps the others.
4. Every kind in the table is refused with a foreign project, an old view, an unknown field or a file that was not displayed.
5. With both switches on Native, no web view exists. A crash, a damaged file and a failed start each return to Native with the same request.
6. The page and Native are compared in ten paired runs: first content, search, a live change and memory, by the [page gates](shared-mac-web.md#renderer-decision-after-the-follow-up) of CL-857.

### D · Desk and strip

**"Answer requests and reviews from one native strip, with one saved draft for both pages"**

*Owns* `apps/macos/Package.swift`, `apps/macos/Sources/ChecklistTrustedControls/**`, `apps/macos/Sources/ChecklistNeedsYou/**`, `apps/macos/Sources/ChecklistApp/NeedsYou/**`, `OwnerActions/**`, `Evidence/**` and `Media/MediaIntakeUpload.swift`, `apps/macos/scripts/affected_checks.py`, `apps/macos/Tests/ChecklistNeedsYouTests/Desk/**`, `apps/macos/Tests/ChecklistOwnerActionsTests/**`, `apps/macos/Tests/ChecklistStorageSettingsTests/**`.

*First commit, a pure move:* the two new targets, the moved files, `package` where the module line now cuts, and the import lines, also those in `App/`, `Connection/`, `ChecklistSharedWeb` and the tests. No behavior changes, and the whole Mac suite passes. **C and D share files only up to this commit.** After it, D touches nothing in C's folders.

*Second commit:* the [desk interface](#between-c-and-d) with the native page as its first user, so that C can call it.

*Then does* the rest of the desk, the [strip](#the-strip), the native viewer with its credit, [drafts](#drafts), the [changed form](#when-the-request-changes) and [security](#security-of-an-answer). The native page moves to the same desk and keeps its look.

*Done when*
1. Every case of `request-cases.json` gives the same signed arguments from both pages.
2. All 23 protection cases pass, and each named fault makes its test fail.
3. A form, target file or direction that changes during a held read signs nothing and keeps the draft.
4. A draft survives a reload, a crash of the page, the switch, a dropped connection and a restart, and appears in a second window.
5. Two windows and a lost reply give one answer.
6. `ChecklistOwner` has at most 5,000 lines, and no limit, baseline or exception changed.

### Between C and D

Both work against this small interface. It comes with D's second commit. Until then C builds the surfaces, the scope of several projects, the switch and the links, which do not need it. Names may change, but not the split: **only D's module can give credit for a look, build arguments or send.**

```swift
@MainActor package final class RequestDesk {
    package static func of(_ client: ChecklistClient, _ request: InboxEntry.ID) -> RequestDesk
    package var projection: DraftProjection { get }      // version, values, files, saved, changed
    package func edit(_ field: String, _ value: WatchValue, version: Int) async throws -> DraftProjection
    package func attach(_ file: URL, to field: String) async throws
    package func remove(_ file: Int, from field: String) async throws
    package func checkUpload(_ file: Int, in field: String) async throws
    package func look(at files: [Int])                   // opens D's viewer, which gives the credit
    package func flush() async throws
}
package struct AnswerStrip: View { package init(session: AnswerSession) }   // C places it below the page
```

Between A and B the interface is the [new fields](#new-fields) and one function of `checklist-web-core`:

```text
requestState(detail, draft) →
  { form: "short" | "long",
    missing: [{ field_id, reason: "answer" | "file" | "look" | "note" }],
    actions: { answer, partial, clarification, cannot_do, snooze, unsnooze, cancel: null | reason },
    answers: [ … as in request-cases.json … ] }
```

Between B and C it is the [table of requests](#what-the-page-may-ask) and the projection of the draft.

### Who changes which file

| Path | A | B | C | D |
| --- | --- | --- | --- | --- |
| `server/**`, `docs/server/api.md`, `web-client.md`, `architecture.md` | ● | | | |
| `apps/macos/Tests/Shared/request-cases.json` | ● | | | |
| `apps/web/**` | | ● | | |
| `ChecklistSharedWeb`, `ChecklistApp/App`, their tests | | | ● | first commit only |
| `Package.swift`, `affected_checks.py`, new targets, `NeedsYou`, `OwnerActions`, `Evidence`, their tests | | | | ● |
| `apps/macos/Bundle/WebApp.sha256`, [ui.md](ui.md), this page | CL-863, at the join | | | |

- **Order.** A, B and D start together. C starts after D's first commit. The join starts when all four have passed review.
- A child that finds an error in this contract reports it in its hand-in. Only the join edits this page, so no two tickets write it.
- `server/Cargo.lock`, `server/Cargo.toml` and `server/sql/catalog.json` belong to A here, and other server work changes them too. The orchestrator plans A beside CL-744 and its successors.
- CL-864 builds its Mac part on C's surfaces. Its work in `ChecklistSharedWeb` starts after C.
- Warm trees only, as the [build rules](../agents/project-rules-cleanup.md#build-and-check-efficiency-owner-direction-29-november-2026) say. C and D both build Swift, so they take turns in the one warm Mac lane.

### E · Not needed for the page

**"Answer a request with a file that stays on this Mac"** makes the machine proof of [row 134](#row-134-needs-its-own-ticket). It changes the machine host, the CLI and the Finder panel. It can come before or after. Until then CL-863's first acceptance item is met with the exception that the native page has today, and the join names it.

### The join: CL-863

1. Pin the reviewed web build in `WebApp.sha256`.
2. Exercise every row of the function table on a scripted server, on both pages. A reviewer who wrote none of it ticks the rows.
3. Measure opening, memory and keyboard use beside the native page on the same Mac, one run at a time. Put worse numbers first.
4. Release in this order: server, then web, then Mac. Each step works with the older others.
5. Native stays the default. A release, the change of the default and the removal of the native page each need their own authority. CL-866 and STOP 3 are untouched.

## Open points

| Point | Proposal | Who decides |
| --- | --- | --- |
| The answer of a short form is one press without a dialog | Keep. The strip shows the whole answer, waits 400 ms and takes one fresh press | Independent audit of D |
| Opening the file counts as looking | Keep. Closer look of Media review has the same rule | Independent audit of D |
| Row 134 as its own ticket | Keep | Orchestrator |
| The alert defect in the installed app | C repairs it for both pages. When C is far away, repair it alone first. It is a change of one read | Orchestrator |
| No prototype was drawn for this page | B starts with pictures of the five main states and gets a UI review before the rest | Orchestrator |
