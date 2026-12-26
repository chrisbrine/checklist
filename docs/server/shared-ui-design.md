# Shared interface design

The design of every page that the web, Mac and Windows share, starting with Media review, and the field list that the page reads from the server.

| | |
| --- | --- |
| Ticket | CL-891 "Design the shared minimal UI system, Media review UX, and browser read field contract", in CL-T170 "Pass 42 · One shared version for web and Mac" |
| Builds on | CL-857 "Choose how the shared version is built, from one measured take card and a function list for each page": its architecture, its security rules and its function map. Where the two differ, CL-857 wins |
| Used by | CL-860 (Media review, reading), CL-861 (deciding), CL-863 to CL-865 (later pages) |
| Prototype | `prototype.html` with 19 rendered views, attached to CL-891. All names, pictures and notes in it are made up |
| Status | A design. It changes no product code, removes no function and authorizes no release |

Owner, 25 December 2026: "make sure the design is minimal, but beautiful, and minimizes clicks and is easy to use." And: "you should make it be cross platform compatible."
Owner, 6 December 2026: "I did want an improved more minimal look but I still wanted the old features. Never asked for any to be removed from the app."

## The design in seven decisions

1. **The picture is the page.** Controls stay at the edges and stay quiet. No panel, box or color competes with the work under review.
2. **Color belongs to the pictures and to states.** Surfaces are pure gray, because a tinted frame changes how a picture looks. The main button is ink, not a color. Teal marks only links and where you are.
3. **One gray backdrop, the same in light and dark mode.** A sprite is judged under the same conditions by day and by night.
4. **One current item, one strip.** The strip at the bottom names the item, shows its picture and holds every decision. The page moves on by itself after a decision.
5. **The lower edge of the header is the round.** One segment for each item, in the color of its state: progress, map and shortcut in a line three pixels high.
6. **Directions stand where they point.** North-west is at the top left. A missing direction is an empty place that everyone sees.
7. **Rare work is one press away and out of sight.** Every round command of the Mac app sits under Options. None was dropped.

## Design tokens

Every shared page uses these names. A page never writes a raw color, size or duration. They replace the variables at the top of `apps/web/style.css`, whose light and dark values come from an earlier palette.

### Colors

The three numbers are measured contrast on `bench`, `sheet` and `well`. Text needs 4.5, so every row passes on every surface.

| Token | Use | Light | Contrast | Dark | Contrast |
| --- | --- | --- | --- | --- | --- |
| `--bench` | Page behind everything | `#f3f3f3` | | `#131313` | |
| `--sheet` | Cards, header, strip, popovers | `#ffffff` | | `#1d1d1d` | |
| `--well` | Pressed and selected areas, frame of a picture | `#e9e9e9` | | `#0b0b0b` | |
| `--line` | Hairlines. Never the only sign of a control | `#dedede` | | `#303030` | |
| `--edge` | Borders of text fields and selected pills (needs 3) | `#808080` | 3.56 / 3.95 / 3.25 | `#7c7c7c` | 4.45 / 4.04 / 4.72 |
| `--ink` | Main text, main button, current item | `#171717` | 16.16 / 17.93 / 14.77 | `#f1f1f1` | 16.45 / 14.92 / 17.43 |
| `--ink-2` | Second text, idle controls | `#4d4d4d` | 7.62 / 8.45 / 6.96 | `#bdbdbd` | 9.89 / 8.97 / 10.48 |
| `--ink-3` | Facts, placeholders | `#636363` | 5.41 / 6.01 / 4.95 | `#999999` | 6.52 / 5.92 / 6.91 |
| `--on-ink` | Text on the main button | `#ffffff` | 17.93 | `#131313` | 16.45 |
| `--accent` | Links, current place | `#05666e` | 6.04 / 6.70 / 5.52 | `#52bcc3` | 8.26 / 7.50 / 8.75 |
| `--accent-soft` | Behind the current place and a selected row | `#dcebec` | 5.47 with accent | `#17383b` | 5.61 with accent |
| `--focus` | Focus ring (needs 3) | `#0a7a84` | 4.58 / 5.08 / 4.19 | `#5fd0d8` | 10.18 / 9.23 / 10.78 |
| `--danger` | Commands that end or delete a round | `#b3261e` | 5.89 / 6.54 / 5.38 | `#ff8b80` | 8.19 / 7.43 / 8.68 |

The accent is the teal of the Mac app (`checklistAccentText`), so shared and native pages look related while both exist in one window. The web loses its blue.

### States

A state is always **a shape, a word and a color together**. Shape and word carry the meaning alone in grayscale, in forced colors and for a color-blind reader.

| State on the server | Word | Shape | Token | Light | Lowest contrast | Dark | Lowest contrast |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `pending` | Waiting | Empty ring | `--wait` | `#5a5a5a` | 5.68 | `#b4b4b4` | 8.13 |
| `accepted` | Accepted | Filled disc with check | `--accept` | `#1d6b3a` | 5.38 | `#74cf94` | 8.91 |
| `changes_requested` | Changes requested | Filled diamond with mark | `--change` | `#994009` | 5.59 | `#f2a06a` | 8.04 |
| `needs_look` | Needs look | Eye | `--look` | `#3d51b5` | 5.68 | `#a5b4ff` | 8.49 |
| `stale` | Out of date | Dashed ring with mark | `--stale` | `#745300` | 5.80 | `#dcb955` | 8.92 |
| `excluded` | Excluded | Ring with bar | `--out` | `#636363` | 4.95 | `#999999` | 5.92 |
| An agent's suggestion | Suggested | Speech bubble | `--advice` | `#83348a` | 6.13 | `#dd9fe2` | 8.13 |

Plum is reserved for advice. No decision is ever plum, so advice cannot pass for a decision. Ticket states reuse this scheme on later pages: active and ready take `--accept`, review `--look`, blocked `--change`, parked `--stale`, the rest `--wait`.

### Backdrops for pictures

| Token | Value | Use |
| --- | --- | --- |
| `--matte` | `#949494` | Behind sprites and pictures with see-through parts, in **both** themes |
| `--matte-light` | `#e6e6e6` | The owner's choice, for dark work |
| `--matte-dark` | `#262626` | The owner's choice, for glows and light effects |

`#949494` is the lightest gray that keeps 3:1 against both pure white (3.03) and pure black (6.92). One step lighter fails against white. So a black outline and a white highlight both stay visible.

- A picture without see-through parts gets no backdrop. Its frame uses `--well`.
- The page finds out by drawing the loaded picture once at 32 × 32 and reading the alpha values. The files come from the page's own origin, so the browser allows that.
- Pictures have square corners and are never cropped. A rounded corner would cut pixels off a sprite.
- Pixel art uses nearest-neighbor scaling. The shared player follows CL-857.

### Type

System fonts only: SF on a Mac, Segoe on Windows, the platform's own elsewhere. Nothing to download, and native and shared text match.

```css
--font-ui: system-ui, -apple-system, "Segoe UI Variable Text", "Segoe UI", Roboto, sans-serif;
--font-mono: ui-monospace, "SF Mono", "Cascadia Mono", Consolas, monospace;
font: calc(93.75% * var(--text-scale)) / 1.5 var(--font-ui);  /* 15 px at the usual browser setting */
```

| Role | Size | Weight | Line height | Use |
| --- | --- | --- | --- | --- |
| Title | 1.3333rem (20 px) | 640, −0.018em | 1.25 | The round. One on each page |
| Heading | 1.0667rem (16 px) | 620 | 1.35 | An item |
| Body | 1rem (15 px) | 400 | 1.5 | Text |
| Control | .9rem (13.5 px) | 520 | 1.5 | Buttons, places, menus |
| Label | .8667rem (13 px) | 400 to 600 | 1.45 | Captions, facts, states |
| Micro | .7667rem (11.5 px) | 400 to 560 | 1.35 | Rates, dates, group names |
| Key | .7333rem (11 px) mono | 500 | 1 | Shortcut keys, ticket keys in tables |

- Counts, rates, times and positions use `font-variant-numeric: tabular-nums`, so numbers do not jump.
- Sentence case everywhere. No capitals-only labels.
- **Text size.** The base is a percentage, so the reader's browser setting counts. `--text-scale` runs from 0.8 to 1.8 in steps of 0.1, as `WorkspaceTextScale` does. On Mac and Windows the host sets it from ⌘+, ⌘− and ⌘0 (Ctrl on Windows). In a browser those keys stay the browser's own zoom.
- **Layout answers to text.** Breakpoints are container queries in `rem`. A window at 180 percent text therefore changes to the narrow layout by itself. Media queries do not do that.

### Space, shape, depth and motion

| Group | Tokens |
| --- | --- |
| Space | `--s1` .125rem, `--s2` .25rem, `--s3` .5rem, `--s4` .75rem, `--s5` 1rem, `--s6` 1.5rem, `--s7` 2rem |
| Corners | `--r-picture` 0, `--r-control` .4rem, `--r-sheet` .65rem, `--r-pill` 99rem |
| Control height | `--hit` 1.95rem, and 44 px for a coarse pointer. No target is under 24 × 24 px, also when its visible part is smaller. Where 24 px cannot fit, one larger control takes the place of the many ([ribbon](#header)) |
| Depth | Flat with a hairline. Only what floats has a shadow: `--shadow-float` for popovers and receipts, `--shadow-strip` for the strip |
| Focus | 2 px solid `--focus`, 2 px outside, on `:focus-visible`. Never removed |
| Motion | `--quick` 110 ms for hover and press, `--calm` 200 ms for moving to the next item, `cubic-bezier(.2, .7, .3, 1)`. Nothing else moves except the takes |

With `prefers-reduced-motion` every transition is off, the page jumps instead of scrolling, and takes wait on their first frame until Play. Still pictures do not wait: they need no motion.

## Building blocks

| Block | Rules |
| --- | --- |
| Main button | Ink. **At most one on the screen**, always the suggested or the next step |
| Button | Sheet with hairline. Its label is a verb and the thing, and three dots only when more input follows |
| Quiet button | No border until hover. For tools |
| Link button | Accent text, underlined on hover |
| Pill | Filter with shape, word and count. One press, no menu |
| Segments | Two to four views of the same thing. The pressed one is a raised sheet |
| Popover | For a choice or settings. Closes on Escape, on a press outside and after a choice. The page behind stays usable |
| Sheet | Native only. For round administration with a form or a confirmation |
| Receipt | Ink pill above the strip: what was recorded, and Withdraw |
| Notice | One sentence in place, with its action. It never covers a picture |

Use the platform's Popover API for popovers. It gives light dismissal, Escape and the top layer without a script. No block uses an inline `style` attribute in a shipped page. Values that a script sets go through `style.setProperty`, which the content policy allows.

**Words.** Name things as the owner does. Say what happens: "Accept", then "Accepted". An error says what is wrong and what to do. An empty place says what comes next. No IDs, digests, revisions or status codes on a page. Details holds the few that help support.

## Room: three layouts

All three come from one set of rules. Widths are for text at 100 percent.

| Layout | Container | Panes | Media review |
| --- | --- | --- | --- |
| Spacious | 73.3rem and wider (1,100 px) | Places with names · page · Details when asked for | Four pictures in a row. Take card with its notes on the right |
| Compact | 48 to 73.3rem (720 to 1,100 px) | Icon rail, 51 px · page | Still four pictures in a row, because the rail gives its room to them |
| Narrow | Under 48rem | Page alone. Places open from the menu button | Two pictures in a row, notes below them |

Measured in the prototype:

| Window | Columns | Top of the first picture | Picture width | Strip | Sideways scrolling |
| --- | --- | --- | --- | --- | --- |
| 1,280 × 860 | Rail 195 px, page | 216 px | 240 px (four), 355 px (two) | 89 to 107 px | None |
| 1,100 × 740 | Rail 195 px, page | 219 px | 265 px (two) | 106 px | None |
| 900 × 650 | Rail 51 px, page | 201 px | 186 px (four) | 101 px | None |
| 375 × 812 | Page | 200 px | 159 px (two in a row) | Notice, 57 px | None |
| 320 × 640 | Page | 230 px | 131 px (two in a row) | Notice, 57 px | None |

- **Details is the third pane.** At 1,100 px and wider it opens beside the page, 20rem wide. Below that it covers the page as a panel. It starts closed on Media review, so pictures get the room. Later list pages start with it open.
- **Pictures shrink before their names leave the screen.** In the spacious and the compact layout the side of a picture is at most the height of the list minus 9.6rem, but never under 180 px (stills) or 200 px (takes). This is the rule of the Mac app.
- **Stills:** one row while each picture is at least 180 px wide, else two columns, as decided in CL-876.
- **The narrow layout is the exception to both minimums.** It always shows two columns, and a picture is as wide as its column: 159 px at 375 px and 131 px at 320 px. Side by side matters more there than size, and a press on a picture opens it at full width.
- The line between the candidates and the approved picture stands in the gap. All pictures have the same size.
- A filter with no items hides in the narrow layout.
- Respect `env(safe-area-inset-*)` on phones.

Inside the native window the host can draw the rail and the tabs itself. It then opens the page with the capability `chrome: "host"`, and the page starts at the round's title.

## Keys, presses and clicks

### Keys

| Key | Action | Where |
| --- | --- | --- |
| `↓` `↑` | Next or previous item | Page and strip |
| `←` `→` `↑` `↓` | Move by position | Directions |
| `Space` | Play or pause the current take | Page |
| `P` | Play or pause all takes | Page |
| `E` | Past approved examples | Page |
| `I` | Details | Page |
| `Return` | Closer look at the focused picture | Page |
| `V` | Next view: Cards, Directions, List | Page |
| `R` | Choose a round | Page |
| `O` | Options | Page |
| `?` | List of keys | Page |
| `1` to `8` | Pick that candidate | Strip, desktop only |
| `K` | Keep the suggestion, whatever it is | Strip, desktop only |
| `S` | Next suggestion, when the item has several | Strip, desktop only |
| `A` | Accept, as the owner's own choice | Strip, desktop only |
| `C` | Changes requested. Goes to the note first when it is empty | Strip, desktop only |
| `L` | Needs look | Strip, desktop only |
| `N` | Note | Strip, desktop only |
| `⌘Return` (`Ctrl+Return`) | Send the choice that waits for its note | Strip, desktop only |
| `⇧⌘K`, `⇧⌘F` | Keep, Flag. The Mac app's present shortcuts stay | Desktop menu |

- ⌘N, ⌘F, ⌘R, ⌘1, ⌘2, ⌘[, ⌥⌘N and ⌥⌘↑/↓ keep their present meaning and belong to the host. In a browser the page takes no key that the browser uses.
- Single keys work only while no text field has the focus. **Single-key shortcuts** under Options turns them off (WCAG 2.1.4).
- A held key counts once.

**Who hears a decision key.** CL-857 accepts a press on a native control, or a fresh key on the *focused* native control, and automatic focus never goes to a decision button. So when the page opens and after each decision, the keyboard rests at the **neutral place** of the strip: the name of the item. It reads the item aloud and decides nothing. A decision key there moves the focus to its button, and after the [settle time](#safe-speed) Space or Return on that button decides. Whether the key may decide at once from the neutral place is a proposal for CL-861's independent audit, and until it agrees the answer is no. Until then `⌘Return` moves the focus to the waiting choice in the same way. Menu commands go through the same rules. The page never handles `1` to `8`, `K`, `S`, `A`, `C`, `L` or `N`. The strip passes the harmless keys on to the page as requests to move. A pointer press on a picture leaves the keyboard with the strip. Tab, VoiceOver and a text field move it away. The click counts below hold in either case.

### Click budget

Counted from the present Mac code and this design. Scrolling counts as an action.

| Everyday task | Mac app today | Shared page | Keys, if the audit agrees |
| --- | --- | --- | --- |
| Open the first item that waits | 1 click | 1 click | |
| See all its pictures | 0 | 0 | |
| Keep a suggestion and see the next item | 1 click + scroll | **1 click** | `K` |
| Pick another still candidate, next item | 1 click + scroll | **1 click** | `1` to `8` |
| Accept one of several candidates of a take | 3 clicks + scroll | **1 click** | `1` to `8` |
| Request changes with a note | 2 clicks + text + scroll | 2 clicks + text | `C`, text, `⌘Return` |
| Correct the last decision | 4 clicks | **1 click** | |
| Keep an older suggestion instead of the newest | 4 clicks | **2 clicks** | `S`, `K` |
| Show only accepted items, picture round | 3 clicks | **1 click** | |
| See all directions together | 2 clicks | **1 click** | `V` |
| Past approved examples | 3 clicks | **1 click** | `E` |
| Open another waiting round | up to 5 clicks | **2 clicks** | `R`, `Return` |
| Next round after the last item | 1 click | 1 click | `Return` |
| Change between shared and native page | | 1 click | |

A round of 20 stills therefore takes 20 clicks and no scrolling. The Mac app needs 20 clicks and about 20 scrolls.

No everyday action opens a dialog. A confirmation appears only where the native app has one today, plus where CL-857 requires one.

#### Safe speed

Two rules of CL-857 protect against a press that comes too early. Both always apply.

1. **Seen.** The strip takes no decision until the pictures of *that* item were seen: a still for one full second, a take for one complete loop with the time of its last frame **and** at least 1,000 ms of visible playback without a break. A short clip goes on looping until then. A video that does not loop counts only after the owner played it.
2. **Settled.** After every change of what the strip shows, the host takes no press for 400 ms, and every key and button must be released first. Changes are the next item, another suggestion, a live update, buttons that become active, a new receipt, Withdraw and a moved focus. Every further click of a double or multiple click is refused, also after the 400 ms.

Only the second rule stops a double click when the next item was seen before, or when Withdraw appears under the pointer. The strip shows no countdown. A still can be decided about 1.4 seconds after it appears: one second to see it, then the settle time of the buttons that became active.

## Accessibility

| Topic | Rule |
| --- | --- |
| Landmarks | `nav` "Workspace", `header`, `nav` for the project tabs, `main` "Media review", `region` "Decision for …". The skip link leads to the pictures |
| Headings | `h1` the round, `h2` a group, `h3` an item. No level is skipped when there are no groups: items are then `h2` |
| Cards | `article` with `aria-labelledby`. The current one has `aria-current="true"` |
| Pictures | `figure` with a visible caption. Alternative text: caption, item, and its part: "Painted theater, candidate 2 of 3, suggested, for Brazier" |
| Suggestion | Read as "Suggested: Painted theater. *Reason.* Advice from the agent that prepared this round." The word is in the text, also where the eye sees only the mark |
| Strip buttons | Full names: "Pick Painted theater, Brazier". A button that cannot act stays focusable with `aria-disabled` and says why through `aria-describedby` |
| Ribbon | With wide segments: `role="toolbar"`, one Tab stop, arrow keys inside, each segment "3 of 6: Moon gate, Waiting". With narrow ones: one button that opens the List |
| Directions | `role="group"`. Reading order runs clockwise from North. The empty place reads "North, no take yet" |
| Filters | Buttons with `aria-pressed` and their count |
| Live region | One polite region. It says results only: "Brazier accepted with Painted theater. Hanging lantern, 2 of 6." Loading speaks after two seconds. Nothing speaks on each loop |
| Errors | `role="alert"` only for a decision that failed. Other failures stay in their place as text |
| Focus | Moves only on the reader's own action, with one exception: when the strip moves on or the focused part goes away, the host puts it on the neutral place of the strip, the name of the item. Never on a decision button, the receipt or Withdraw. A closed popover returns it to its button. A refresh keeps it by item and part, as `replace()` in `dom.js` does |
| Zoom | 200 percent browser zoom and 180 percent app text: no lost function, no sideways scrolling |
| Forced colors | Shapes, borders and `Highlight` outlines carry selection and state |
| Moving pictures | Pause for one card and for all, always visible (WCAG 2.2.2). No sound without a press |

The strip is an AppKit or Windows control with the same names, roles and order. VoiceOver and Narrator reach it as the next region after the page, and their activation route works under the rules of CL-857.

## Web, Mac and Windows

The page is one build. It asks what the host can do and never looks at a platform name.

| | Web | Mac (WKWebView) | Windows (WebView2, later) |
| --- | --- | --- | --- |
| Rail, tabs | Page | Host or page | Host or page |
| Strip | One line of text, no buttons | Native, AppKit | Native, the host's own control |
| Decisions, notes, unsent text | None | Native desk, signed | Off until its own audit passes |
| Shared or native page | Absent | One click, by window | Absent until a native page exists |
| Round commands | Absent. Options shows list and page settings only | Native sheets | Native sheets, when built |
| Closer look | The page's inspector | Native inspector with verified files | Native inspector |
| Files | Same-origin media route | Verified handle from the host | Verified handle from the host |
| Modifier in key hints | Browser's own | ⌘ | Ctrl |
| Text size | Browser zoom | ⌘+, ⌘−, ⌘0 | Ctrl +, −, 0 |

The browser says: "You can look at everything here. Decisions are signed in the Checklist desktop app." It shows no disabled button, because a dead control promises something that the browser never does.

Required engine functions: container queries, `:has()`, `color-scheme`, the Popover API, `inset`, `100dvh`. The prototype gave the same layout in Chromium and in Playwright's WebKit, within 5 px. WebView2 uses the Chromium engine, but it has not been tested. The product tests of CL-858 and CL-859 must repeat this in the real hosts.

## Media review: the page

### Header

1. **Project tabs.** Media shows the number of *rounds* that wait, not items. The tab is present when a review type is turned on or something waits. On the desktop, Shared and Native sit at the right.
2. **The round.** Its title is the button that opens the round list. Below it: state, "2 of 6 decided", linked ticket.
3. **Views.** Cards, Directions (only for types with character, action and direction fields) and List. Play all or Pause all appears only when something moves.
4. **Filters.** All, Waiting, Accepted, Changes requested, Needs look, each with its count. Excluded and Out of date join them when they have items. At the right, for rounds with directions: Current list, or one character and action.
5. **Ribbon.** One segment for each item in list order.
   - **While every segment is at least 24 px wide,** each one is a control. Its line is 3 px high, and its target reaches 24 px in height.
   - **When they get narrower,** the ribbon is one single control across the whole width, "Items of this round, 14 of 60 decided". It opens the List, where every item has a row. The segments then only show progress and are hidden from screen readers.
   - **Over 200 items** it shows bands in proportion to the counts.

Media review opens the first round and item that wait. **All** is the first filter and the default, because the owner's picture page shows every item. The page goes to the first waiting item in it. A saved filter counts for that review type. When it hides the item that a link or an alert asks for, the page shows all items for this visit and says "Your saved filter hides this item, so every item is shown for now", with **Use saved filter**.

### Choosing a round

One popover, one press for each round: *Waiting for you*, *Open, nothing waiting*, *Draft*. Then two folded lines: *Earlier rounds* (closed, canceled, archived) and *Retired types*. The review type is a filter at the top, so a type need not be chosen first. Each line has the title, the type and "4 waiting" or "9 of 9". Over twelve rounds a search field appears.

A round opened from Retired types is history: everything can be read and nothing can be changed.

### A card

| Part | Content |
| --- | --- |
| Head | Name, state. A decided item adds the choice and the date: "Accepted · Painted theater · 24 December" |
| Pictures | By kind, see below |
| Reason | The newest current suggestion with its note, marked as advice, with its author. "From checks" when a check made it. With several: **2 more suggestions** opens all of them in place, each with its choice, note and author. Every candidate with a current Accept suggestion carries the mark |
| Hint | "Look at: …", three lines, then **More** |
| Earlier decision | One quiet line with its note, when the take changed after a decision |
| Links | **Past approved**, **Details**, **Closer look…** A press on a picture is Closer look too |

The name of a take is "Character · Action · Direction · Take", made only from its fields. A missing field is named: "Direction not set". Anything else uses its title.

| Kind of round | Pictures | Controls |
| --- | --- | --- |
| Looping takes | New take and one comparison piece at the same size: the first video reference, else the first picture. Other references are small, with their names | Play and Pause in the caption of the new take. "8 fps" when a rate is stated |
| Still pictures | All candidates, then the approved picture behind a line | **None.** No Play, no Pause, no rate |
| Videos that do not loop | Candidates side by side | One Play starts all of them together. Sound from the first. One playing card at a time |
| Sounds | One row for each candidate with a player and its length | One plays at a time |
| Texts | Columns of plain text at reading size, 65 characters wide | Equal parts can be folded |
| Mixed and general types | Pictures first, then text, then other files by name | Download, or Open in on the desktop |

- **Candidate names** follow `TakeKind.names`: plain file names when they tell all of them apart, else "Candidate 1". An only candidate is "Take", or "New take" beside a reference, and never "Candidate 1". The number in the caption is the key on the desktop. The browser shows no key.
- **Watched loop.** A 3 px line runs along the foot of the new take. When one full loop and at least one second were seen, the buttons of the strip become active. A clip under one second goes on looping, and the line starts again. There is no ring, no percentage and no badge.
- **Takes load** when their card comes near, at most two files at once, and give their memory back when they leave.

### Directions

A compass of nine places. Eight hold the directions and the middle holds the name, "7 of 8 directions" and **Play together**. All takes run from one clock. A press on a direction makes it the current item, and the strip follows. With more than one take for a direction the newest is shown, and small numbers switch between them. The same compass works at 320 px, three across.

A filter does not remove a direction from the compass. It dims it, because a hole would look like a missing take. That holds for each filter: state, suggestions and notes.

### List

A table: picture, item, state, suggestion, note, ticket, and up to eight columns of the owner's choice. Two levels of groups show as "Bram › Gather 7". Selecting a row makes it the current item, and Return opens its card.

### The strip

| Place | Content |
| --- | --- |
| First line | Small verified pictures (36 pt, 32 pt from four on), the name on the card, why a decision is not possible yet, note, **More decisions** |
| Second line | The decisions, see [below](#suggestions-and-the-owners-own-choice) |

- **The note is shown whole.** A suggestion's note stands in the field in quieter ink with the advice mark. What the owner types replaces it and becomes the owner's. The field grows to four lines and then scrolls. While any part is out of sight, **More note text** stands below the field. It is always visible then, VoiceOver and Narrator read it, and a press shows the rest in the strip. What is signed is the whole note.
- **Changes requested needs a note.** Without one, the press goes to the field and the strip says "Write what should change, then press Changes requested again." With several candidates it means that none fits.
- **More decisions** holds Exclude (needs a note), Link item ticket and Verification info: the whole target, basis and suggestion ID.
- **Each thing once.** The strip shows the note of the suggestion, so the card of the current waiting item leaves it out and keeps only the badge **Suggested**. The other cards, decided items, closed rounds, a browser and Details show the text.
- **After a press** the page goes on at once, and the receipt says "Sending…" and then what was recorded. **Withdraw** takes the decision back with one more press. The receipt stays eight seconds, longer under the pointer or with focus. Pressing the checked choice of a decided item withdraws it too. The receipt is a native control of its own: it is bound to the decision that it names, not to the current item, and shows its item, choice and note. If CL-861's audit wants more, the press opens the native confirmation.
- **A refusal** never moves the page away. The receipt says why and offers **Go back**.
- **No answer yet:** "It is not certain that this decision arrived." with **Check receipt** and **Retry original**.
- **While not possible** the strip says why: "Watching…", "This picture did not load", "The round’s context changed. An agent must update the round first." When the take is ready, it says nothing.
- **Last item:** "All 6 decided · 6 unsent". The page has the count of each outcome, and the Close sheet warns about what is unsent. While decisions of the round were not sent to a linked ticket, the filled button is **Send result to ticket…**, because [a closed round cannot send](#options). Else it is **Next round: …**. Beside it is **Close round…**.
- **Closed, canceled and archived rounds** have no decisions in the strip. It says "This round is closed. Its decisions stay as they are." A closed round offers **Create follow-up round…**.
- **Go on to the next item** can be turned off under Options.

#### Suggestions and the owner's own choice

An item can have several current suggestions: an agent may suggest Accept for candidate A and for candidate B, or first a flag and later Accept. The service keeps all of them current, and each one can be kept. So can the strip:

- It starts with the newest. It says who gave it: "Suggested by Painter", or for a flag "Changes requested · Painter". With several it says "1 of 2" with ‹ and › (`S`). One press changes the note, the filled button and the choice together.
- **Keep is always the filled button and always signs the suggestion that the strip shows**, with its own ID. The host takes choice, candidate and note from its own native read of that suggestion. It never combines the note of one suggestion with the candidate of another.
- When the shown suggestion stops being current, the strip says "This suggestion was replaced", shows the newest and signs nothing.
- **Accept is always there for the owner's own choice**, also when Keep means Changes requested. It never needs a menu.

| The strip shows | Buttons, the filled one first |
| --- | --- |
| No suggestion, one candidate | Accept · Changes requested… · Needs look. None is filled |
| Suggests Accept, one candidate | **Keep: Accept** · Changes requested… · Needs look |
| Suggests Changes requested, one candidate | **Keep: Changes requested** · Accept · Needs look |
| Suggests Needs look, one candidate | **Keep: Needs look** · Accept · Changes requested… |
| Suggests Exclude. The service allows it, always with a note | **Keep: Exclude** · Accept, or Pick with several candidates · Changes requested… · Needs look |
| Several candidates, one suggested | Pick: one button for each with its verified picture, the suggested one **filled** · Changes requested… · Needs look |
| Several candidates, a flag suggested | **Keep: Changes requested** or **Keep: Needs look** · Pick: one for each · the other flag |

- As soon as the owner changes the note, the filled button loses "Keep:" and signs the owner's own decision. With "Keep: Accept" that button then reads "Accept". No case hides the owner's own Accept behind a menu.
- A pick of another candidate than the shown suggestion's is the owner's own decision. The suggestion's note leaves the field, as in the Mac app. To keep that candidate's *own* suggestion, step to it first.
- **Clear flag** stands beside the note while the shown suggestion is a flag. The service clears by take and not by suggestion: it takes away **every** current flag of that take, older ones too, and hides flags that an agent adds to the same take later. Accept and Exclude suggestions stay. (`dismissed` in `engine/decisions.rs` compares the take.) With several flags the button therefore says "Clear 2 flags". The service refuses to dismiss an Accept or Exclude suggestion, so none is offered. The Mac app shows a Dismiss… button for them today and gets a refusal.

In a Draft round of a type with review in draft, the filled button is **Publish and decide…**. It opens the native publication sheet with the exact ready items. The two confirmations of CL-857 stay separate.

The strip is drawn, hit-tested and spoken by the host, outside the web view, and is never covered. The page proposes. The host resolves, shows, checks and signs. Only what the strip shows can be signed.

### Options

| Group | Entries | Browser |
| --- | --- | --- |
| This list | Sort, Group by, Then by, Suggestions, Columns, With notes only | Yes |
| This page | Backdrop, Go on to the next item, Single-key shortcuts | Backdrop, shortcuts |
| This round, Draft | New item…, Intake…, Publish…, Link ticket…, Cancel round… | No |
| This round, Open | Group decisions…, Create rework tickets…, Create follow-up round…, Send result to ticket…, Link ticket…, Review context…, Close round…, Cancel round… | No |
| This round, Closed | Result sent (receipt), Create follow-up round…, Archive…, Delete… | Receipt |
| This round, Canceled | Archive…, Delete… | No |
| This round, Archived | Delete… | No |
| Media review | New round…, Review types… | No |

Each entry opens the present native sheet. The menu shows the entries of the round's state and one line that says where the others are. Every entry was checked against the states that the service accepts:

| Command | States that the service accepts |
| --- | --- |
| Decide, keep, withdraw, group decisions, rework, close | Open |
| Clear flag, item and ticket links, item edits, intake, publish, cancel | Draft, Open |
| **Send result** | Draft, Open. A Draft has no decisions, so the menu offers it in Open only |
| Follow-up round | Open, Closed |
| Archive | Closed, Canceled |
| Delete | Closed, Canceled, Archived |

**A closed round cannot send its result.** `round_state` in `checklist-store-media-decisions/src/engine.rs` refuses it with `MEDIA_ROUND_CLOSED`. The Mac menu offers it today for closed rounds and always gets that refusal. The shared page does three things instead:

1. **Before closing** it says what would be lost. The close sheet begins with "3 decisions were not sent to LAN-388. A closed round cannot send them." (without a key when the round has several destinations) and offers **Send result first**. The numbers are `result.unsent` and `result.without_ticket` of the header. Decisions without a linked ticket reach nobody, and the sheet says that too.
2. **After closing** the place of the command shows the receipt: "Result sent · 24 December · LAN-388", or "· 51 tickets". It opens the list of those tickets, 50 at a time with **More tickets** at its end. The receipt is readable in the browser too.
3. **When nothing was sent,** it says "The result was not sent before this round closed" and points to Create follow-up round… and to the linked ticket, where a note can be written.

### When something is missing

| Situation | Text | Action |
| --- | --- | --- |
| Nothing waits | "No review waits for your decision." | Newest open round below |
| Draft without files | "Nothing to review yet. The agent is still adding files." | |
| Filter without a match | "No item matches this filter." | Show all |
| File missing for the new take | "This item came without a separate file of the new take. An agent must add it." in its place | |
| Format that the page cannot draw | "This page cannot draw “walk.mov”." in its place | Closer look…, Download |
| File does not load | The reason, and Retry only when it can help | Retry |
| Round is gone | "This round is no longer available." | Choose a round |
| Reading fails | Last good page stays, with "Not up to date" and when it tries again | Try now |
| The connection of the desktop app drops | The app closes the page. Afterwards the same round, filter, item and [scroll position](web-client.md#the-place-after-a-dropped-connection) are there again, without a notice | |
| The round is gone after such a drop | "The round that you had open is no longer available. This is the next one." | Close |
| Access refused | Pictures are cleared at once | Sign in |

A new take without a picture always keeps its place, so nobody takes the earlier one for the new one.

## Every function has a place

All 76 rows of CL-857's Media review map: 30 from the 10A report, 40 changes since then, six recorded gaps. "Clicks" counts from the open round. **None is removed.** N means native only.

### From the 10A report

| Row | Function | Place | Clicks |
| --- | --- | --- | --- |
| 207 | Project Media workspace, types, retained history | Media tab. Round list, Earlier rounds, Retired types | 1 to 3 |
| 208 | Create a type, adopt a reviewed revision | Options · Review types… (N) | 2 |
| 209 | Enable a starter type | Options · Review types… (N) | 2 |
| 210 | Rename, retire, browse retired rounds | Options · Review types… (N). Browse: round list · Retired types | 2 |
| 211 | Choose a round by state, paging, refresh | Round list. More rows load on scrolling. Refresh in the tab bar | 2 |
| 212 | Create a Draft round | Options · New round… (N) | 2 |
| 213 | Add a Draft item, link item or round to a ticket | Options · New item…, Link ticket… (N). Strip · More · Link item ticket | 2 |
| 214 | Intake from Finder files with mapping | Options · Intake… (N) | 2 |
| 215 | Intake from pasted lines and TSV | Options · Intake… (N) | 2 |
| 216 | Resume, assign, skip, confirm, capture | Options · Intake… opens the running one (N) | 2 |
| 217 | Preview the ready set and publish | Options · Publish…, or the filled button of the strip (N) | 1 to 2 |
| 218 | Filters, paging, columns, sort, two groups | Pills. Options · This list | 1 to 2 |
| 219 | Exact comparison with reference, candidates, notes | Card and strip | 0 |
| 220 | Inline stills and exact pictures | Card | 0 |
| 221 | Video and sound comparison, open original | Card, Closer look… | 0 to 1 |
| 222 | Direction grid, item action, reload, common play | Directions, strip, Play together | 1 |
| 223 | Quick review, suggestions, play all, Keep and flag keys | Cards, `K`, `L`, `P`, ⇧⌘K, ⇧⌘F | 1 |
| 224 | Past approved examples and their originals | Card · Past approved | 1 |
| 225 | Approve project context or a direction | Options · Review context… (N). A notice opens it when it is needed | 1 to 2 |
| 226 | Reconcile a changed context | The same sheet (N) | 1 to 2 |
| 227 | Accept, Needs look, Changes requested, Exclude | Strip. Exclude under More decisions | 1 to 2 |
| 228 | Adopt or dismiss advice, clear a flag, withdraw | Keep, for each current suggestion. Clear flag beside the note. Withdraw on the receipt | 1 to 2 |
| 229 | Bulk selection with exact preview | Options · Group decisions… (N) | 2 |
| 230 | Apply, resume, retry failures, receipts | The same sheet (N) | 2 |
| 231 | Close a round after its checks | Options · Close round…, and beside Next round (N) | 1 to 2 |
| 232 | Cancel with reason, archive, keep history | Options (N). History: round list | 2 |
| 233 | Delete an eligible round, deletion receipt | Options · Delete… (N) | 2 |
| 234 | Successor round | Options · Create follow-up round… (N) | 2 |
| 235 | Rework preview and tickets | Options · Create rework tickets… (N) | 2 |
| 236 | Send the result to the ticket | Options · Send result to ticket…, or the strip after the last item, while the round is Open (N). Closed: the receipt | 1 to 2 |

### Changes since then

The number is the row's place in the table "Media review and decision recovery".

| Row | Function | Place |
| --- | --- | --- |
| 1 | Media stays out of Needs You | Media tab only |
| 2 | Opens the first waiting round and item, else Open, then Draft | Start of the page |
| 3 | From a count or alert to its take, with a reason when it is gone | Start of the page, notice above the cards |
| 4 | A reason for every action that is not possible | Strip, Options entries, sheets |
| 5 | Saved options once a visit, a hiding filter set aside | Notice with Use saved filter |
| 6 | The chosen item stays through layout, paging and refresh | One current item in Cards, Directions, List and strip |
| 7 | Few reads after many changes. Ended, failed, reset and old reads told apart | Loader rules, "Not up to date" |
| 8 | Muted loops in view at the stated rate, sharp pixels, unload | Take card, shared player |
| 9 | Earlier and new take start together, model sheet, other references | Take card |
| 10 | Reduce Motion, page pause, own choice by card | Play in the caption, Pause all |
| 11 | Pictures shrink before the decision hides, small windows, large text | Layout rules |
| 12 | Both players from one time on Play together | Directions, video card, Closer look (N) |
| 13 | Latest advice with reason, author, note, not a decision | Reason line in plum. Older current ones open below it |
| 14 | Advice fills only empty fields and leaves again | Note of the strip (N) |
| 15 | Keep only for unchanged advice, else the owner's own choice | Strip (N) |
| 16 | Seen after one full visible loop, reset on interruption | Line on the take, strip (N). At least one second, see [safe speed](#safe-speed) |
| 17 | Size, verification and playback failures explained | In the place of the picture |
| 18 | The take keeps its slot, missing files named | In the place of the picture |
| 19 | Inspect an unavailable original before deciding | Closer look… |
| 20 | One desk for all views and windows | Native. All views show its state |
| 21 | Other views refresh, newer text and picks stay | Native desk |
| 22 | Unsettled items and drafts left out of group decisions, by name | Group decisions… (N) |
| 23 | Check receipt, retry, release a decision that never arrived | Receipt and strip (N) |
| 24 | Pending state of a deleted round ends on proof | Receipt text (N) |
| 25 | Received decision with expired receipt | Receipt text (N) |
| 26 | Closed round and changed manifest told apart | Receipt text (N) |
| 27 | Rounds counted, not items. Tab shown by type or waiting work | Tab |
| 28 | Stills, videos and image slots open on a simple page | Still card. No playback controls |
| 29 | One row above the minimum width, else two columns | Layout rules |
| 30 | Plain names or numbers, one order | Captions and strip buttons |
| 31 | Suggested candidate spoken, one press to pick | Caption, strip |
| 32 | Next review, hidden items named, errors shown, Show all | Next round. Pills with counts. Show all |
| 33 | Ordered by title, opens at the top, empty round explained | Start of the page |
| 34 | A still counts after one second, also with Reduce Motion | Strip (N) |
| 35 | Videos on request, together, one sound, one card | Video card |
| 36 | Departed videos stop. GIFs move. Text and sound keep access | Video, sound and text cards |
| 37 | Few loads at once, retries, stop when hidden | Loader rules |
| 38 | Waiting rounds belong to the project. Old tabs go away | Tab |
| 39 | Equal titles by ID. Tall cards load | List order, loader rules |
| 40 | A refused read explained above the tabs, no other list below | Notice |

### Recorded gaps, now with a place

| Gap | Place |
| --- | --- |
| Keep all recommendations | Options · Group decisions… (N). The shared page only opens that native sheet. Today it opens with nothing chosen, and the owner chooses the items there. Opening it with every suggested item chosen would be a change of the native sheet, not of this page |
| Cards for missing directions | The empty place in Directions |
| Details popover | Details, `I` |
| Ticket controls from a card | Details shows the linked ticket and opens it. Strip · More · Link item ticket |
| Withdraw by a second press | Receipt, or the checked choice again (N) |
| One press in a Draft | **Not reached.** Publish and decide… still needs the two confirmations of CL-857 |

## Read contract for CL-860

This is the field list that CL-860 needs before coding. It describes seven new reads. It adds no write.

### Three findings that shape it

1. **The browser cannot open pictures of decided items.** `MediaPath::require_visible` in `checklist-store-media-service/src/browser_media/source.rs` looks an item up in the *waiting* list. Decided items, closed rounds and past approved examples answer 404 today. New lists without this change would show empty frames.
2. **The native item page reads row by row.** `page_row` and `owner_row` in `checklist-store-media-authoring/src/lists.rs` make several statements for each item, and the page does not carry the files. The shared page needs its own set-based statement.
3. **Live updates do not know media.** Rounds and items arrive as `needs_you`, together with every ticket change. Changes of review types and of context arrive as nothing.

### Routes

The browser uses these paths through the gateway. The desktop host uses the same path behind `/v1/owner/web`, for example `/v1/owner/web/v1/projects/{p}/media/types`. Both return the same JSON.

| Native read | Path after `/v1/projects/{p}/media` | Read kind | Query names | Reply |
| --- | --- | --- | --- | --- |
| `media_navigation` | `/types` | `MediaTypes` | `limit`, `cursor` | `Page<MediaType>` |
| `media_round_page` | `/rounds` | `MediaRounds` | `type_id`, `state`, `limit`, `cursor` | `Page<MediaRound>` |
| `media_round_header` | `/rounds/{r}` | `MediaRoundHeader` | `directions` or `tickets`, each a cursor | `Detail<MediaRoundDetail>` |
| `media_item_page` | `/rounds/{r}/items` | `MediaItems` | `filter`, `limit`, `cursor` | `MediaItemPage` |
| `media_item_counts` | `/rounds/{r}/counts` | `MediaItemCounts` | `filter`, `item_id` | `Detail<MediaCountsDetail>` |
| `media_item_get` | `/rounds/{r}/items/{i}` | `MediaItemRead` | | `Detail<MediaItemDetail>` |
| `media_approved_examples` | `/rounds/{r}/items/{i}/examples` | `MediaExamples` | `match`, `limit`, `cursor` | `Page<MediaExample>` |

- `{p}` is the `p1_` selector. `{r}` and `{i}` follow `path_id`.
- Every page has **at most 50 rows** (`MAX_ROWS`), 25 without `limit`. Examples: at most 8, 4 without `limit`. The native limits of 100 stay native.
- `state`: `live` (draft and open, the default), `earlier` (closed, canceled, archived), or one exact state. A round that is being deleted (`deleting`, `tombstone`) is never listed and answers 404.
- Replies are at most `PAGE_BYTES` (4 MiB) for items, one item, the header and the examples, and `SMALL_PAGE_BYTES` (256 KiB) for the rest. A page that is too large returns fewer rows and a cursor, as `fitting_rows` does.
- Rights: `ProjectsRead` and `MediaRead`. No new right and no change of a grant. The linked ticket needs `TicketsRead` as well, see [linked tickets](#linked-tickets).
- Refusals: 400 for a bad name or value, 403 `CAPABILITY_FORBIDDEN`, 404 for another project, a missing round or an item of another round, 409 `CURSOR_RESET`, 413 `RESULT_TOO_LARGE`. The page shows them in its own words.

**Two IDs in one path.** `ReadPath` has one `object` today. Add `item: Option<&str>`, and put it into `Scope::selector()` and into the cursor's fence. Without that, two items of a round share one ETag. `ReadKind::paged()` lists what is *not* paged, so the header, the counts and the item must join that list.

**Two lists in the header.** Directions and the destinations of the receipt have no upper limit in the service. The header brings the first 50 of each, their number, and a cursor when more follow. `/rounds/{r}?tickets=…` or `?directions=…` returns the same header with the next 50 of that one list. Directions are also shortened by bytes, like any page. Only one of the two names is allowed at a time, and their values pass `cursor_valid`. `without_cursor()` drops them as well, and the binding of each cursor names its list instead, so a cursor of one list is refused for the other. A header that carries a cursor takes the hourly ETag (`bucketed`), as pages with a cursor do.

### The `filter` value

Compact JSON as unpadded base64url, like the ticket filter. Closed struct `MediaView`, unknown names refused.

| Field | Type | Limit | Native field |
| --- | --- | --- | --- |
| `dispositions` | list of states | 6, no repeats | `filter.dispositions` |
| `same_as` | `{item_id, field_ids}` | 3 fields | `filter.metadata`, by reference and not by value |
| `suggestions` | `has`, `none`, `no_changes_requested` | | `has_agent_suggestion`, `agent_suggestion_excludes` |
| `has_note` | true | | `filter.has_note` |
| `note_item_ids` | item IDs with unsent notes | 200, only with `has_note` | `filter.note_item_ids`. The desktop host fills it in. A browser has no unsent notes and never sends it |
| `columns` | field IDs | 8 | `list.visible_columns` |
| `group_by` | field IDs | 2 | `list.group_by` |
| `sort` | `{field_id or key, order}` | 3 | `list.sort`. Keys `order`, `title`. Orders `ascending`, `descending`, `declared_choice_order` |

**`same_as` instead of values.** The native filter carries the values of a group in the address. A `long_text` value may have 65,536 bytes, which no address can hold. The only view that uses this filter is the group choice, and each of its groups has an item that stands for it. So the page names that item, and the server takes the values from its shown target. An item matches when it has the same value in every named field, or lacks it as well. An item of another round is refused with 404. When the named item is gone, the page returns to Current list and says so. No text of a review stands in an address.

`hidden_item_ids` is not offered. The Mac uses it only to ask whether a filter hides one item. `counts?item_id=` answers that directly.

#### The budget of an address

`TARGET_BYTES` allows **16,384 bytes for path and query together**. The edge, the gateway (`admission.rs`) and the server (`browser/reads.rs`, also behind the owner prefix) all hold to it. The filter gets a fixed part of it, so every legal request fits on both ways in, and so does its next page:

> **`filter` has at most 8,192 bytes of JSON, which is 10,923 characters in the address.**

| Part, at its longest | Bytes |
| --- | --- |
| Owner prefix `/v1/owner/web` | 13 |
| `/v1/projects/` and the selector of a project ID of 512 bytes | 13 + 1,027 |
| `/media/rounds/` and a round ID of 512 bytes, every byte as `%XX` | 14 + 1,536 |
| `/items?filter=` | 14 |
| The filter | 10,923 |
| `&limit=50&cursor=` and a cursor (44 sealed bytes, always 59 characters) | 17 + 59 |
| **Items, next page** | **13,616** of 16,384 |

| Longest legal address | Bytes | Left |
| --- | --- | --- |
| Items with cursor | 13,616 | 2,768 |
| Counts with an `item_id` of 512 bytes | 15,086 | 1,298 |
| Examples with `match` and cursor | 6,299 | 10,085 |
| Rounds with `type_id` and cursor | 2,702 | 13,682 |
| Header with a cursor for one of its lists | 2,674 | 13,710 |

- `limit` and the length of the cursor are part of the sum from the start. **A first page that is accepted can always go on.**
- The constant `MEDIA_FILTER_BYTES` stands beside `TARGET_BYTES`. Page, gateway and server use the same one. A test builds the five addresses above with the owner prefix and fails when one of them passes the limit. `TARGET_BYTES` itself does not change.
- **The page checks before it sends.** Ordinary settings with field IDs of 16 characters take about 700 bytes. Only very long field IDs come near the limit. Then the last setting is not taken, and the page says "Too many columns for this list. Remove one first."
- **Unsent notes.** The byte limit decides how many fit, not a number of notes. For orientation: 191 UUIDs beside ordinary settings, and 93 beside field IDs of 256 plain characters. Quotes, backslashes and control characters in an ID take more room, because JSON escapes them. The host adds them in list order while they fit. When some are left out, the list says "12 more items with unsent notes are not listed here" with **Show in the native page**. Nothing is left out in silence.

### Shapes

New records go to a new file `media.rs` beside the present browser records (`protocol/dto`). Conventions of the present records hold: revisions, versions, sizes and counts are decimal strings, times are RFC 3339 in UTC, an absent value is `null`. `MediaOriginal`, `MediaReference` and `MediaReview` exist already.

```rust
record!(MediaType { id: String, project_id: String, revision: String, title: String,
    state: String /* draft, adopted, retired */, enabled: bool });

record!(MediaRound { id: String, project_id: String, revision: String, type_id: String, type_title: String,
    type_retired: bool, title: String, state: String, item_count: String, waiting_count: String,
    task: Option<MediaTask>, created_at: String });
record!(MediaTask { id: String, key: Option<String>, title: Option<String>, status_name: Option<String> });

record!(MediaRoundDetail { summary: MediaRound, layout: MediaLayout, fields: Vec<MediaField>, slots: Vec<MediaSlot>,
    rubric: String, direction_count: String, directions: Vec<MediaDirection>, more_directions: Option<String> /* cursor */,
    context_changed: bool, cancel_reason: Option<String>, predecessor_round_id: Option<String>, result: MediaResult });
record!(MediaResult { sent_at: Option<String>, ticket_count: String, tickets: Vec<MediaTask>,
    more_tickets: Option<String> /* cursor */, unsent: String, without_ticket: String });
record!(MediaLayout { kind: String, loops: bool, review_in_draft: bool, frame_rate: Option<f64>,
    frame_rate_field_id: Option<String>, primary_slot_id: Option<String>, reference_slot_ids: Vec<String> });
record!(MediaField { id: String, label: String, kind: String, choices: Vec<String> });
record!(MediaSlot { id: String, label: String, kind: String });
record!(MediaDirection { id: String, kind: String /* rubric, direction, project */, text: String, truncated: bool,
    created_at: String });

pub struct MediaItemPage { #[serde(flatten)] pub page: Page<MediaItem>, pub counts: MediaCounts, pub marks: Vec<MediaMark> }
record!(MediaCounts { total: String, shown: String, pending: String, accepted: String, changes_requested: String,
    needs_look: String, stale: String, excluded: String });
record!(MediaCountsDetail { project_id: String, round_id: String, counts: MediaCounts, item: Option<MediaItemShown> });
record!(MediaItemShown { id: String, shown: bool });
record!(MediaMark { id: String, title: String, disposition: String });

record!(MediaItem { id: String, project_id: String, round_id: String, revision: String, target_id: Option<String>,
    title: String, order: String, disposition: String, published: bool, ready: bool,
    metadata: Vec<MediaFact>, group_path: Vec<MediaGroup>, hint: Option<String>, task: Option<MediaTask>,
    review: MediaReview, advice_count: u32, advised_candidates: Vec<u32>, originals: Vec<MediaOriginal>, missing: Vec<MediaMissing>, texts: Vec<MediaText>,
    decision: Option<MediaDecision> });
record!(MediaFact { field_id: String, value: MediaValue });
record!(MediaGroup { field_id: String, value: Option<MediaValue>, item_count: String });
record!(MediaMissing { candidate: Option<u32>, label: String, take: Option<bool>, reason: String });
record!(MediaText { candidate: Option<u32>, reference: Option<MediaReference>, label: String, text: String,
    truncated: bool, size: String });
record!(MediaDecision { disposition: String, note: String, candidate: Option<u32>, decided_at: String, current: bool });

record!(MediaItemDetail { summary: MediaItem, advice: Vec<MediaAdvice>, follow_up: Option<MediaFollowUp> });
record!(MediaAdvice { id: String, suggestion: MediaSuggestion, created_at: String, state: String /* current, dismissed, outdated */ });
record!(MediaFollowUp { kind: String /* ticket, worker_reason */, task: Option<MediaTask>, reason: Option<String> });

record!(MediaExample { id: String, project_id: String, round_id: String, item_id: String, target_id: String,
    title: String, round_title: String, source_name: String, decided_at: String,
    originals: Vec<MediaOriginal>, texts: Vec<MediaText> });
```

`MediaValue` is an untagged text, finite number or boolean. `MediaSuggestion` gains three optional fields: `id: Option<String>`, `candidate: Option<u32>` and `author: Option<String>`. Pages of the present release ignore them.

### Field by field

*Kept* names the field of the reply. *Left out* never reaches the page, on any host.

**`media_navigation` → `types`**

| Native field | Reply |
| --- | --- |
| `types[].id`, `project_id`, `revision`, `title`, `state`, `enabled` | The same names. `revision` as text |
| `enabled[]` | Left out. The page filters by `enabled` |
| `revision` (of the project) | Left out. Only the native starter command needs it |
| `starter_id`, `draft_revision_id`, `adopted_revision_id`, `adoptions[]`, `restorations[]`, `retired_by`, `owner_proof_id` | Left out |
| `origin`, `author`, `author_session_id`, `created_at`, `updated_at`, `record_references` | Left out |

Turned-on types come first, then by title, then by ID. At most eight are turned on, so the first page always has them all. The native cap of 100 types does not apply, because the list is paged.

**`media_round_page` → `rounds`**

| Native field | Reply |
| --- | --- |
| `rows[].id`, `project_id`, `revision`, `type_id`, `title`, `state`, `created_at` | The same names. `title` at most 512 characters |
| | New: `type_title`, `type_retired`, `item_count`, `waiting_count`, and `task` as the header has it |
| `offset`, `has_more` | Cursor of the browser pages |
| `type_revision_id`, `context_id`, `manifest_id`, `attention_ids`, `dismissed_suggestions`, `closure`, `cancellation_reason`, `last_result_sent`, `predecessor_*`, `successor`, `task_id`, `task_linked_by`, `canceled_by`, `archived_by`, `closed_by`, author fields, `record_references` | Left out |

`type_id` becomes optional, so one read fills the round list. Order: newest first by `storage_order`. `waiting_count` counts `pending` and `stale` items by the rule of the waiting list, so it agrees with the tab.

**`media_round_header` → `rounds/{r}`**

| Native field | Reply |
| --- | --- |
| Round fields as above, `task` | `summary` |
| `type_revision.schema.layout` | `layout`. A plain text layout becomes `kind`. `reference_slot_id` joins `reference_slot_ids` at its end, as the Mac card orders them |
| `type_revision.schema.fields[]`, `slots[]` | `fields`, `slots`. `required`, `material` and `max_candidates` are left out. A missing label is made from the ID, as in `review.sql` |
| `type_revision.rubric` | `rubric` |
| `context_sources[]` | `directions`: `kind` from `instruction_kind`, or `project`. `text` from `body`, or the readable project context, cut at 16,000 characters with `truncated`. All of them in the order of `source_ids`, 50 in one reply, with `direction_count` and `more_directions` |
| `context_attention` | `context_changed` |
| `cancellation_reason`, `predecessor_round_id` | `cancel_reason`, `predecessor_round_id` |
| `last_result_sent.at`, `last_result_sent.sends[].task_id` | `result.sent_at`, `result.tickets`, see [the receipt](#the-receipt-has-no-upper-limit). An old receipt without `sends` has one destination, the ticket of the round, as `previous` in `results.rs` reads it |
| | New: `result.unsent`, the decisions that Send would send now, and `result.without_ticket`, those that have no ticket to go to. `unsent` follows `gather_member` and `changed` in `results.rs`: a changed or withdrawn decision counts again |
| **`observed_context_token`** | Left out. It is part of what a decision signs |
| `manifest` (`id`, `digest`, `items`, pages), `context` (signature, source IDs), `attention[]`, `attention_sources[]` | Left out |
| `closure_readiness`, `closure_readiness_blockers`, `rework`, `intakes[]`, `project_context_approval`, `project_context_approval_required` | Left out. Their native sheets read them |
| `definition_signature`, `last_result_sent.decision_ids`, `sends[].decision_ids`, `message_id`, author fields, `record_references` | Left out |

**`media_item_page` → `rounds/{r}/items`**

| Native field | Reply |
| --- | --- |
| `rows[].id`, `revision`, `target_id`, `order`, `title`, `disposition` | The same names |
| `rows[].metadata` | `metadata`: the asked columns, plus `character`, `animation_label`, `direction` and `take` when the type has them, for the plain name |
| `rows[].group_path[]` | `group_path` |
| `rows[].task`, `task_id` | `task`: the item's own ticket. The page falls back to the round's |
| `rows[].agent_suggestion_dispositions` | `review.suggestion`, the newest current one, complete. `advice_count` says how many are current, and `advised_candidates` which candidates a current Accept names, so that every mark is right without another read. All three look at the newest 100 suggestions, the window of the native read, so that row and item always agree |
| `rows[].decision_id` | Left out. `decision` has what a reader needs |
| `counts`, `total` | `counts`. **Different from native:** the states count without the `dispositions` part of the filter, so all pills are right after one read. `shown` counts with it |
| `has_more`, `next_cursor` | The same names |
| `snapshot`, `requires_current_observation`, `round_id` | Left out. `parent_id` is the round |
| | New: `published`, `ready`, `hint`, `review`, `originals`, `missing`, `texts`, `decision`. They come from the item read, so a card needs no request of its own |
| | New: `marks` for the ribbon, first page only, all items of the round in list order. Empty over 200 items |

`hint` is the `hint` field, at most 4,000 characters. `texts[].text` has at most 2,048 characters here. `decision.note` has at most 4,000.

**`media_item_counts` → `rounds/{r}/counts`**

| Native field | Reply |
| --- | --- |
| `counts`, `total` | `counts`, as in the item page |
| `round_id` | `round_id`, with `project_id`, because this reply has no page around it that names them |
| `snapshot`, `requires_current_observation` | Left out |
| | `item`: the ID that was asked for and whether the filter shows it. `null` without `item_id`. 404 for an item of another round |

**`media_item_get` → `rounds/{r}/items/{i}`**

| Native field | Reply |
| --- | --- |
| `id`, `round_id`, `project_id`, `revision`, `title`, `order`, `task`, `published`, `disposition` | `summary` |
| `target.id`, `target.title`, `target.metadata`, `target.publication_ready` | `summary.target_id`, `title`, `metadata` (all fields here), `ready` |
| `target.candidate_ids[]`, `candidates[].slots[]` | `review.candidates`, and place, slot and label of each file. Candidate IDs are left out |
| `originals[]` with a file | `originals`: `reference_id`, `version`, `sha256`, `filename`, `size`, and `candidate`, `reference`, `take` |
| `originals[]` with `availability: unavailable` | `missing`: `reason` is `missing` or `unavailable` |
| `candidates[].slots[].text`, `inline_evidence[]` | `texts`, whole here, at most 256 KiB each. Without digest and slot ID. When all texts together take more than 3 MiB of the reply, the longest are cut until they fit, with `truncated`, and the page says "Cut. The whole text is in Closer look on the desktop" |
| `decision` | `summary.decision`. `candidate` is the place of `winner_id`. `current` is false when the take changed since. A withdrawn decision gives `null` |
| `suggestions[]` | `advice`, newest first, at most 100 as in the native read. `id` names the record. `candidate` is the place of `winner_id` in **that suggestion's own** `candidate_ids`. `state` is `current`, `dismissed` or `outdated`. The choice can be any of the four that the service accepts, `excluded` too |
| `agent_suggestions[]` | The entries with the state `current`. **Any number can be current, also with the same choice** |
| `rework_link` | `follow_up` |
| `owner_dispositions` | Left out. The host reads what can be signed |
| `target.review_basis_signature`, `review_basis_base64`, `content_*`, `material_*`, `context_signature`, `context_id`, `type_revision_id`, `manifest_id`, `stored_review_basis_signature`, `attachment_owner_id`, `attachment_reference_ids` | Left out |
| `candidates[].content_signature`, `source_name`, `intake_row_id`, `object_ticket_id`, `attachment_id` | Left out |
| `decision.owner_proof_id`, `manifest_digest`, `supersedes_decision_id`, `adopted_suggestion_id`, `bulk_*`, author fields, `record_references` | Left out |

**`media_approved_examples` → `…/examples`**

| Native field | Reply |
| --- | --- |
| `examples` (`enabled`, `page_size`), `expanded` | Gone. The page reads only after the press on Past approved, and `limit` is the size |
| `examples.match_fields` | `match`: a JSON list of at most three field IDs as base64url. Field IDs may contain commas, so a plain list would be ambiguous |
| `examples.target_ids` | Not offered. No present view uses it |
| `examples[].decision_id` | `id` |
| `target_id`, `item_id`, `round_id`, `title`, `round_title`, `source_name` | The same names |
| `decision_created_at` | `decided_at` |
| `slots[]`, `original_references[]` | `originals`, `texts`, of the winner only, so at most 8. `texts[].text` has at most 2,048 characters here. The whole text comes from the item read of the example's own `round_id` and `item_id` |
| `metadata`, `type_id`, `winner_id`, `review_basis_signature`, `context_id`, `type_revision_id`, `decision_origin`, `decision_author_session_id` | Left out |
| `historical_context_label`, `display_only`, `grants_current_approval`, `candidate_cap`, `capped`, `collapsed` | Left out. The page says "For comparison only", and no reply can approve anything. The window of 64 stays as the service and the Mac app have it. `match` narrows what falls into it |

### Linked tickets

`MediaTask` carries text of a ticket, so it follows the rights and the life of that ticket and not of the round.

| Case | `task` |
| --- | --- |
| No link | `null` |
| The reader has no `TicketsRead` on the project. A grant with only `ProjectsRead` and `MediaRead` is legal | `null` |
| The ticket is in the Trash or purged. The waiting list hides it by the same rule | `null` |
| Else | ID, key, title and the name of its status |

The reply does not say which of the first three applies, and the page shows no link and no hint. `result.tickets` and `follow_up.task` follow the same rule. A result that went only to hidden tickets has `ticket_count` 0 and shows its date alone.

**Staying current.** Rights: grant and generation are part of the ETag and of the cursor (`BrowserRead::binding`), so a changed right gives a new reply. Ticket: the ETag of a reply with links also covers a fingerprint of those tickets (ID, revision, Trash and purge state) and the taxonomy revision, which changes with a renamed status. They are the tickets that the asked round and its items link, for the header also **every** destination of its receipt, and for the round list those that its rounds link. A ticket that was renamed, moved to the Trash or restored therefore never comes back as 304. The cursor does **not** cover it, so work on tickets does not restart a long round. The page rereads the header and the rows with that ticket when a `tickets` change names a ticket that it shows, or names none. A ticket that comes *back* from the Trash is unknown to the page, so its link returns with the next media change or Refresh. Nothing hidden is shown in the meantime.

#### The receipt has no upper limit

Every item of a round can have its own ticket (`link_item` in `rounds/changes.rs`), and `finish` in `results.rs` keeps one entry for each destination. So a receipt can name more than 50 tickets, and a decoder limit alone would refuse a valid round. Therefore:

- **Hidden first, then counted, then paged.** The server takes away the destinations that the reader may not see. `ticket_count` is the number that is left, and `tickets` are the next 50 of those. Neither tells that others exist.
- **The receipt stays as it was sent.** It names the tickets that hold the results, also from earlier sendings. When an item gets another ticket later, the receipt still names the old one. The next sending puts the new one in its place. So the list comes from `sends` and never from the present links.
- **The cursor marks a place in the stored `sends` list,** hidden ones included, and it is sealed. A ticket that is hidden or comes back between two pages moves no other one. A new sending changes the round, answers `CURSOR_RESET`, and the page reads the header again.

### What never leaves the server

Host paths, workspace paths and Finder bookmarks. Object keys, buckets, provider versions, lease and hold IDs, transfer addresses, release secrets. Tokens, challenges, proofs and signatures. The context token, manifest digests and review bases. Principals, sessions, machine names and issuers. Internal sequences (`storage_order`, event numbers, epochs). A reply is built from a closed struct, never by removing fields from a stored record, so a new stored field stays inside until someone adds it here.

The object digest and version stay, because the media address needs them and they identify a file that the reader may open anyway.

The native desk keeps using `/v1/queries/…` for everything that it signs. It never takes a value from the page.

### Checks in `checklist-web-core`

One exported decoder for each read: `decodeMediaTypes`, `decodeMediaRounds`, `decodeMediaRound`, `decodeMediaItems`, `decodeMediaCounts`, `decodeMediaItem`, `decodeMediaExamples`. `Scope` gains `object_id` for the item. A reply that fails any rule is refused whole.

**Every reply proves whose it is.** Pages carry `project_id` and `parent_id`. The header, the item and the counts carry their own IDs. The decoder compares them with what was asked, and the loader compares the generation of the request, so a late reply of another round or item is dropped.

**A limit never refuses or hides what the service accepts.** The server keeps every reply inside the limits below, so the decoder only finds faults:

| What | How |
| --- | --- |
| Texts that can be longer | The server cuts them, as `left(…)` in `review.sql` does today: titles and file names at 512 characters (a round title may have 2,000), labels at 120 (they may have 256 bytes), authors at 120. `MediaText` and `MediaDirection` say it with `truncated` |
| Lists with a limit in the service | The same limit here: 20 fields, 64 choices, 8 slots, 8 candidates, so 64 files. 100 suggestions, the window of the native read |
| Lists without one | A cursor to the rest: types, rounds, items, examples, directions, destinations of the receipt |

| Record | Rules beside the shared page rules (`page_valid`: version 1, project, parent, at most 50 unique rows, cursor only with more rows) |
| --- | --- |
| All | IDs pass `id_valid`. Revisions are positive decimals and counts are decimals. Titles have at most 512 characters. Labels have at most 120 |
| `MediaType` | `state` is one of three. `enabled` only with `adopted` |
| `MediaRound` | `state` is one of five. `waiting_count` ≤ `item_count`. Waiting is 0 unless the state is draft or open |
| `MediaRoundDetail` | `summary.id` is the asked round. At most 20 fields and 8 slots with unique IDs. Every slot that the layout names exists. A rate is 1 to 240. `rubric` and `text` have at most 16,000 characters. At most 50 directions with unique IDs. `direction_count` is at least their number, and equal to it when a header without a query has no `more_directions`. A `cancel_reason` only in a canceled or archived round |
| `MediaItem` | `round_id` is the parent. `disposition` is one of six. At most 64 originals and 64 missing with the present `originals_valid`. `candidate` ≤ `review.candidates` ≤ 8. `advised_candidates` are unique and ≤ `review.candidates`. `advice_count` ≤ 100, and 0 exactly without `review.suggestion`. At most 2 groups. `published` needs `target_id`. A current decision agrees with `disposition` |
| `MediaCounts` | The six states add up to `total`. `shown` ≤ `total` |
| `MediaCountsDetail` | `project_id` and `round_id` are the asked ones. `item` is present exactly when an item was asked for, with that ID |
| `MediaResult` | `tickets` only with `sent_at`. At most 50 in one reply, unique, and none twice when the page joins the parts. `ticket_count` is at least their number, and equal to it when a header without a query has no `more_tickets`. `more_tickets` only with at least one ticket |
| `MediaMark` | At most 200, unique, and as many as `total`, or none |
| `MediaValue` | Text has at most 65,536 characters. A number is finite |
| `MediaItemDetail` | `summary.id` is `object_id`. At most 100 pieces of advice with unique IDs, newest first. The number of current ones is `summary.advice_count`, and the first current one is `summary.review.suggestion`. **Several current ones with the same choice are valid** |
| `MediaExample` | At most 8 rows. `round_id` differs from the asked round. At least one original or text. **An empty page with a cursor is valid here**, unlike in `page_valid`, see [examples](#past-approved-examples-in-one-set) |
| `MediaSuggestion` | The new reads allow **four** choices, with `excluded`. `review_valid` keeps its three for the waiting list, whose statement leaves `excluded` out. `candidate` only with `accepted`, and then always when the item has several. `id` is present in the new reads. `author` has at most 120 characters |

Plain names, rates, order of pieces and reasons are computed here too, from the cases in `apps/macos/Tests/Shared/take-pieces.json`, so that no page and no host has its own rule.

### ETags and live updates

- All seven reads are `cacheable`. The validator comes from the fence **before** the page is read, as for the other lists, so an unchanged page costs three small statements and returns 304.
- Fence families: `media_round`, `media_item`, `media_review_type`, `media_review_context`, `media_intake`, `project`, `import_receipt`. **Ticket and object events are left out on purpose.** Every ticket change in a busy project would otherwise reset the cursor of a long round. Linked tickets have their own part in the ETag, see [linked tickets](#linked-tickets). Refresh sends no `If-None-Match`.
- The cursor is the sealed offset of the present pages. It is bound to reader, grant, session, path, item, filter and fence. A change in between answers `CURSOR_RESET`, and the page starts again in the background without losing the current item. No read stores a snapshot, unlike the native page.
- Add the live class **`media`** as the eleventh in `CHANGES` and `Projection`, for the five media kinds under `MediaRead`, with the owner visibility that `needs_you` has for rounds and items. `paired()` allows 10 classes today and needs 11.
- `needs_you` keeps `media_round` and `media_item`, because the tab count uses that list. It gains `media_review_type`, because `review_type_count` decides whether the tab shows.
- `routes.js`: the new paths have the class `media` and the capability `media_read`.
- **Old pages are safe.** `Frontier` treats a class that it cannot decode as "everything changed" and reads again. They stay correct and read more until they are reloaded.

### Pictures of decided items

`GET /v1/web/projects/{p}/media/{round}/{item}/{target}/{reference}` keeps its form, so the edge needs no change for it. `require_visible` changes from "is waiting" to "the reader may read it":

1. `ProjectsRead` and `MediaRead` on a project that is not archived, checked under the present lock.
2. The round is in one of the five states, and the item belongs to it and is not deleted.
3. In a Draft, the present readiness rule stays.
4. The target is the one that the item shows (`selected_target`). For an example, a target with the same review basis is accepted as well.
5. The file is held by that target, available and not marked for removal, with the exact version and digest. This is the present rule.

`NeedsYouRead` is then no longer part of this check. Any other combination stays 404 without saying which part failed.

### Statements

| Read | Statements | Shape |
| --- | --- | --- |
| Fence, grant, fingerprint of linked tickets | 3 | The third only for replies with links |
| Types | 1 | By `(project_id, family)` |
| Rounds | 1 | 51 rounds first, then counts for those only, by `(project_id, family, round_id)` |
| Header | 4 | Round, definition and context by key. Directions in one set, 51 from the place of the cursor, with their number. Result: members, their decisions and the sent ones in one set. Destinations: `sends` with their places, joined to the visible tickets, 51 from the place of the cursor, with their number |
| Items | 3 | Members and filters as in `listed_items.sql`, with counts, `LIMIT 51` and marks. Then `review.sql` extended to the page's rows, as one set. Then `originals.sql`, as one set |
| Counts | 1 | The first statement without rows |
| Item | 4 | The same two sets for one row, then advice, then follow-up |
| Examples | At most 7, whatever they contain | [Below](#past-approved-examples-in-one-set) |

- **The number of statements never grows with the number of items, candidates, files, manifest pages, directions or destinations.** The table gives upper limits. A test counts the statements of each read for one row and for the largest case and expects the same number.
- Do not call `owner_items` in a loop, and do not raise its limits.
- Large records keep part of their text in `payloads`. Read them inside the set with `retention_receipt_payload`, as `review.sql` does.
- Every statement is a file under `include_str!` or has `sql_variants()`. Run `server/scripts/update-sql-catalog.sh`, then the `sql_plans` gate. Add nothing to the allow list.
- **No migration is expected.** `media_records_scope_idx`, `media_records_type_idx` and the primary key cover these reads. If the plan gate asks for an index, plan it as its own ticket.
- Put the new projections into a crate of their own. `checklist-store-project-access` had 5,121 lines on 25 December 2026, tests included, and the limit is 5,000 without tests. CL-858 splits `checklist-wire` (4,174 lines before the split), so the records go to the part that owns `protocol` after it. The crate map in `architecture.md` changes with it.

#### Past approved examples in one set

`approved_example` proves one example record by record. That is right for a lease of one file and too dear for a page. Counted from its code, one example costs **8 + candidates + files + 2 for each predecessor**, and with a paged manifest also **pages + ⌈pages ÷ 16⌉ + 2**. Records whose text is in `payloads` add a read each. Four cases, counted without such extra reads. They show the size of the problem and are no upper limit:

| One example with | Statements |
| --- | --- |
| 1 candidate, 1 file | 10 |
| 8 candidates with 1 file each | 24 |
| 8 candidates with 8 files each | 80 |
| The same, manifest of 64 pages (2,048 items) with the item on the last page, 3 predecessors | 156. A page of 8 such examples: 1,248 |

The page therefore proves its examples **together**, in at most seven statements. A page with at least one candidate always takes all seven:

| | Statement | Proves |
| --- | --- | --- |
| 1 | The asked round, the item and its shown target, with the values for `match` | The reader's place |
| 2 | The present candidate query: one row for each accepted head in another round of the type, `LIMIT 65`, each with its **place** from 1 to 64, then the places of this page, at most 8 | Order and the window of 64 |
| 3 | For these: target, source round, item, decision, owner proof (`examples_owner_proof.sql`) and both manifest roots, joined by key | `source_eligible`, everything in `decision_matches`, digest of the review basis, manifest of the decision |
| 4 | Pages of those manifests, ordered by manifest and ordinal, **read as a stream of rows** | Digest of each manifest (`ManifestDigest`), and membership in the decision's and in the current manifest |
| 5 | Candidates and current targets, by a list of IDs | The winner is a candidate, and the take has the same review basis today |
| 6 | Predecessors of borrowed candidates, one recursive query with a cycle guard. It also runs when nothing is borrowed, and then starts from an empty list | `prove`, item by item back to its owner |
| 7 | All files, as one set joined as in `managed_original.sql` | Each file is held by that target, available, and has the exact version, size and digest |

- **No proof is dropped and none is weakened.** Take the conditions out of `approved_example`, `decision_matches`, `source_eligible`, `verify`, `contains`, `prove` and `managed_original` as pure functions over loaded records. The lease keeps its record-by-record reading and the page uses the set, and both call the same functions. So no rule exists twice.
- Statement 7 does not lock, because the page only shows. The picture route proves the file again under its lock before a byte leaves.
- One failed proof removes that example alone, as today. A page can therefore be **short or empty and still have a cursor**.
- **The cursor counts places, not rows.** A place is *done* when its example is in the reply or a proof refused it. The next cursor stands behind the last place that is done, and there is a cursor as long as a place of the window is left. When bytes shorten a page, the first example that did not fit is not done and begins the next page. `page()` in `browser/rich/pages.rs` cannot be used as it is: it adds the number of *rows* to the offset and ends at an empty page, so it would repeat places and stop too early.
- **The page reads on until it has something to show or the window ends.** One press on Past approved follows the cursors until at least four examples are there or no cursor is left. **More** goes on from that cursor in the same way. No number of reads ends the run, because each read finishes at least one place. The window therefore ends after at most 64 reads: 16 at four places a read, 32 at two, 8 at eight, and more only when bytes shorten pages. Meanwhile the page says "Looking through earlier rounds…". "No past approved example yet" appears only when no cursor is left. A cursor that comes back unchanged is an error and ends the run. Closing the examples ends it too.
- **One example always fits,** because it has only the winner's files and short texts. So no example can block the places behind it.
- **Gate.** One fixture with 8 examples of 8 candidates with 8 files each (512 files), manifests of 64 pages and three predecessors. The number of statements must equal that of one example with one file: seven. Four such examples, which is what one read asks for, must take at most 250 ms at the 95th percentile on the production-shaped database, and the seven plans must pass `sql_plans`. When time fails, lower the page to two examples before anything else changes.
- **Parity.** For each condition, one fixture that breaks only that condition. The lease and the page must both refuse it, and both accept the unbroken one.

### Edge rules

The edge refuses what it does not know with its own 404, and no server log shows it. Change `apps/web/testing/edge.js` and Fleet's `stacks/checklist/web-active.caddy.tmpl` together, **and release the edge first**. In the template the seven lines carry the `@M4@` mark and belong to matcher `@api`. Start from Fleet's current main branch.

`SEG` stands for the present segment pattern `(?:[A-Za-z0-9_~!$&'()+,;=:@.-]|%20|%[89A-F][0-9A-F])+`. Write it out in both files. Each `Q(…)` stands for `([?](?:…)(&(?:…))*)?$`.

| Read | Path after `^/v1/projects/p1_([0-9a-f]{2})+/media` | Query names in `Q` |
| --- | --- | --- |
| Types | `/types` | `limit=[1-9][0-9]{0,2}`, `cursor=[A-Za-z0-9_-]+` |
| Rounds | `/rounds` | `type_id=[^&]*`, `state=(live\|earlier\|draft\|open\|closed\|canceled\|archived)`, `limit`, `cursor` |
| Header | `/rounds/SEG` | `(directions\|tickets)=[A-Za-z0-9_-]+` |
| Items | `/rounds/SEG/items` | `filter=[A-Za-z0-9_-]+`, `limit`, `cursor` |
| Counts | `/rounds/SEG/counts` | `filter`, `item_id=[^&]*` |
| Item | `/rounds/SEG/items/SEG$` | None |
| Examples | `/rounds/SEG/items/SEG/examples` | `match=[A-Za-z0-9_-]+`, `limit`, `cursor` |

The complete expressions let 11 good paths pass and refuse 15 bad ones (`edge-rules.mjs`, attached). `@cacheable` already covers them. The diagnostic probe login gets none of them.

### What CL-860 must prove

1. Browser and owner web return the same JSON for all seven reads.
2. A second project, a round of another project, an item of another round, a missing right and a revoked grant are refused, for lists and for picture bytes.
3. A test adds a private field to a stored record and finds it in no reply.
4. One statement count for 1 and for 50 items.
5. Decided, closed, canceled, archived and example pictures open. Deleted ones do not.
6. A decision during paging leads to one restart and keeps the current item.
7. Old page with new server, and new page with old server: no error, and the waiting list still works.
8. The page runs through a real Caddy with the changed template, not only against `edge.js`.
9. **Suggestions.** Two current Accept suggestions for candidates A and B, an older flag behind them and one that suggests Exclude: all four arrive, both marks show, and each can be kept by its own ID. A note of one is never signed with the candidate of the other. Clearing the older flag takes every flag and leaves the others. (The keeping is part of CL-861.)
10. **Addresses.** The longest legal filter works through gateway and owner prefix, for the first and the next page. One byte more is refused by the page, the gateway and the server alike.
11. **Examples.** The gate and the parity cases above. Then the window: places 1 to 32 fail and 33 is valid. Only place 64 is valid. All 64 fail. Each with 4 and with 2 places a read, and once with pages that bytes shorten in the middle. Every valid example appears once, no place is skipped or repeated, and the run ends.
12. **Linked tickets.** Without `TicketsRead`, and after the ticket goes to the Trash, no reply and no 304 brings its key, title or status.
13. **A closed round** shows its receipt and offers no Send. `result.unsent` equals the number of lines that the service would send.
14. **The receipt.** 50 and 51 items, each sent to its own ticket: one reply, then two, and every ticket once. With 51 destinations of which two are in the Trash, `ticket_count` is 49 and there is no cursor. Without `TicketsRead` it is 0. An item that is linked to another ticket after sending keeps the old one in the receipt. A destination that no item links any more goes to the Trash: the next read is no 304 and does not name it. The same 50 and 51 for directions.
15. **Limits.** A round title of 2,000 characters, a label of 256 bytes and a type with 8 candidates of 8 files pass every decoder.

## Order of work

| Step | Ticket | Takes from here |
| --- | --- | --- |
| Tokens, blocks and layouts in `style.css`, split by area | CL-858 | Design tokens, Building blocks, Room |
| Edge rules, then the seven reads and picture access | CL-860 | Read contract |
| Cards, ribbon, round list, filters, List, Directions | CL-860 | Media review: the page |
| Host page, capability list, switch | CL-859 | Web, Mac and Windows |
| Native strip with previews, whole notes, every current suggestion and receipts. Close sheet and closed menu without a dead Send | CL-861 | The strip, Options, Keys |
| Later pages | CL-863 to CL-865 | Tokens, blocks, Details as third pane |

Any part can ship alone. New tokens can go live with the present page.

## Open points

| Point | Why it is open | Default |
| --- | --- | --- |
| Decision keys through a strip that holds the keyboard | CL-861's audit decides whether a key may decide from the neutral place, because CL-857 asks for a key on the focused control | A key moves the focus to its button. Space or Return there decides |
| Moving on at once, before the server answers | It is faster, and a refusal then speaks about an earlier item | On, with a switch |
| One press to withdraw | The Mac app asks for a confirmation today | One press on the receipt. The confirmation stays in Closer look |
| Windows | Neither host nor audit exists | No decisions |
| Real fonts and real pictures | The pictures of the prototype use Inter in place of SF and Segoe, and drawings in place of real work | Repeat in CL-862 with the owner's own round |
