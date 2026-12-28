# Shared administration on the desktop

On 27 December 2026 the owner chose “Share all seven areas.” Shared Project Settings, Storage and Media administration now join the four [workspace pages](shared-workspace-pages.md). Each starts in Native. Media setup and round management have separate switches, independent of Media review. The Mac owns the installation, project, displayed records, drafts, receipts, file pickers, confirmation and signing. Browser permissions do not change.

## Pair interfaces for version 1

CL-942 "Connect shared administration pages to trusted Mac controls" owns `apps/web/workspace-admin.js`, `workspace-admin-bridge.js`, `apps/macos/Sources/ChecklistWorkspaceAdminHost`, its tests and package registration. Each pair supplies the following entry module under `apps/web` and a desk under `apps/macos/Sources`. Use the same Swift module name plus `Tests` under `apps/macos/Tests`. Keep sibling helpers, tests and CSS under the same web prefix. Notify the host owner of any additional package dependencies and CSS entry file.

| Area and Swift AdminArea case | Web entry | Swift module | Example displayed controls |
| --- | --- | --- | --- |
| settings | workspace-admin-settings-page.js | ChecklistWorkspaceProjectAdmin | edit_identity, save_identity |
| storage | workspace-admin-storage-page.js | ChecklistWorkspaceStorageAdmin | select_backup, preview_prune |
| intake | workspace-admin-intake-page.js | ChecklistWorkspaceMediaIntake | choose_files, publish |
| rounds | workspace-admin-rounds-page.js | ChecklistWorkspaceMediaLifecycle | select_items, close_round |

Pairs agree their own display DTO and exact control and field names. Put them in a pair-owned contract or fixture. The host treats those names as labels for controls the native desk has just offered. No label dispatches an API command.

### Web

Export synchronous `mountAdmin(root, port, resume)` returning `{destroy(), suspend()}`. The shell supplies a dedicated element and frozen port for each mount. The page owns rendering, focus and loading states. A page without local edits can omit the optional third argument and `suspend` method. Ignore late results on destroy. Each port promise resolves to a fresh snapshot, including after a refusal by the desk. A rejected request never means the action succeeded. Read again before another attempt. Do not retry proposals automatically.

```js
export function mountAdmin(root, port) {
  // port.area === "settings". The same shape applies to the other three areas.
  let active = true;
  async function show() {
    const snapshot = await port.read();
    if (active) root.textContent = snapshot.display.name;
  }
  void show().catch(() => { if (active) root.textContent = "Use Native to continue."; });
  return {destroy() { active = false; root.replaceChildren(); }};
}

// From explicit user actions, with the last rendered snapshot
const saved = await port.draft(snapshot.version, "edit_identity", {name: "Games"});
const result = await port.propose(saved.version, "save_identity");
// Similarly port.propose(version, "choose_files") or port.draft(version, "select_items", {items: "a,b"}).
```

A snapshot is `{version, display, drafts, proposals, status, message}`. The version is an opaque, single-use string. Display is the pair's JSON object. Drafts is an object mapping each offered draft name to an object of exact required field names and their UTF-8 byte limits, for example `{edit_identity:{name:200}}`. All draft values are strings. Proposals is an array of offered names. Only propose a name visible in this snapshot. A proposal has **no arguments**. Status is one of `ready`, `saved`, `pending`, `recorded`, `cancelled`, `stale`, `refused`. Message is plain display text, empty by default. Keep Native available through the shell switch. Never persist snapshots or ask for credentials, commands, paths, file bytes or transfer links.

Validate both the field and the encoded object size before saving. Four full-width digits use 12 UTF-8 bytes. When the limit is ten bytes, keep the entry editable and explain the limit. The bridge rejects this locally without consuming the version. A stale or refused reply is a new snapshot. Explain it even if its message is empty, cancel any waiting press and let the owner recover unsent text within the same authorized scope. If a saved edit changes the target, preview, facts or offered controls, render the new snapshot and require a fresh press. A matching title or section alone cannot establish that the owner saw the new target. Discard transient input on loss of scope.

### Live refresh

For a change, reset or manual refresh in one desktop view, the shell closes the old port immediately. Before removing controls it calls `suspend()` synchronously to collect unsent field values, their comparison data and focus, if any. It destroys the old page, lets the outstanding call finish and mounts the same module with this private, in-memory `resume` value. A newer refresh supersedes an older one. Never transfer a callback, live element, timer, pending proposal or press. No recovery data travels through the bridge or browser storage. Close, loss of access and failure clear it.

Read the desk again before displaying edits. A second interruption during this read must keep the pending edits. A different scope starts clean. Refresh never submits a recovered draft or proposal. The next user edit or explicit press uses the fresh version.

- Settings keeps the selected section within the authorized project visit, even before the first journal entry. Restore edited fields into an equivalent form, allowing for an outstanding draft. When the facts change or the desk returns another section, show a labelled, read-only copy only while the original section is still offered.
- Storage uses the desk's opaque `display.scope` for the same visit and editor. Reconcile only edited fields. Flag a changed size unit under an edited threshold or budget. A unit edit covers both amounts as displayed at that moment. Even when a fresh unit label matches, compare both amounts, show competing pairs with their units and require a choice before saving.
- Intake uses a random `display.scope` for the actual native selection within one visit. Keep it stable when renewing action references on read. Rotate it for a different selection even if the labels match. Recheck the section and draft limits, restore only edited fields and use the newly issued controls. Older displays without this identity must still match their selected references exactly.
- Round management binds unsaved text, selections and keyboard position to `display.target` for one authorized round visit. The visible Refresh button follows the same rules as a live frame. Recheck field and action availability, decision options, item eligibility and references against the fresh display. Drop retired references and never copy edits into previews or receipts.

Round editor navigation saves the complete form. The next read supplies its accepted selections in `display.fields` and at most 24 visible items. For `items`, `successors`, `carry` and `rework`, keep a checked reference if the fresh visible row is eligible or the fresh **same field** includes that off-page reference. A visible loss of eligibility wins. Preserve explicit deselections, including an empty selection. Only selected successors can carry a decision. Preview and receipt paging accept their own controls only.

### Swift

Import ChecklistWorkspaceAdminHost. Conform a feature-owned class to this package protocol. One instance serves one area and one fixed scope. Its owner keeps drafts and the journal outside the transient view.

```swift
@MainActor package protocol AdminDesk: AnyObject {
    var area: AdminArea { get }
    var projectID: String? { get } // nil only for installation Storage
    var authorized: Bool { get } // live, same installation and grant generation
    func read() async throws -> AdminSnapshot
    func draft(_ name: String, values: [String: String]) async throws -> AdminSnapshot
    func propose(_ name: String) async throws -> AdminSnapshot
    func end()
}

struct Identity: Encodable { let name: String }
let page = try AdminSnapshot(
    display: Identity(name: "Games"), drafts: ["edit_identity": ["name": 200]],
    proposals: ["save_identity"], status: .saved, message: "Draft saved."
)
```

Only `display` is required. The other defaults are `[:]`, `[]`, `.ready` and `""`. Use a purpose-built Encodable display struct, never a server reply or a command. Names match `[a-z][a-z0-9_]{0,63}`. Allow at most 128 drafts and 128 proposals, 1–32 fields per draft, 1–32,768 bytes per field, 65,536 bytes per encoded draft, 256 KiB per encoded snapshot and 1,024 bytes per message. Use bounded paging for larger data. Use opaque references for selections and resolve them against the native displayed snapshot. Reject unknown names, stale underlying revisions, invalid values and changed access again in the desk, including after awaits and immediately before any trusted effect. Keep the exact revision, manifest or preview in the desk. Never sign a field dictionary. Rebuild a typed intent, confirm independently in native UI and reconcile uncertain outcomes through the existing journal. A draft never commits a signed change or opens a file. Make `end()` idempotent, invalidate outstanding callbacks and clear transient protected state while preserving recoverable native work.

Compose the feature using `AdminPage(desk: desk, project: project, host: (client, events), preference: preference) { nativeView }`. Use a real authorized `PageProject` from ChecklistSharedWeb for the current window, including the window anchoring installation Storage. With no authorized project use the native view. Pass the corresponding `AdminPreferences(window: windowID, defaults: defaults).settings`, `.storage`, `.intake` or `.rounds` (each a PagePreference). Keep the desk and preferences stable in the parent. The host supplies the independent switch and fallback. Keep native confirmation controls outside the switched content.

### Composition and transport

The app owns one AdminPreferences per window. The four preference suffixes are `admin_settings`, `admin_storage`, `admin_intake` and `admin_rounds` under the existing window PagePreference key. Use the same ChecklistClient and DesktopEvents pair as the window. Replace the desk when its installation, authority generation or native selection changes. The feature factories on the main actor are

- `ProjectAdminDesk(client:projectID:authorized:refresh:)` with a String project ID.
- `StorageAdminDesk(client:projects:projectID:authorized:open:)` with authorized [StorageProject], including archived projects, optional fixed project ID and a native (StorageLink) -> Void callback.
- `IntakeDesk(client:project:authorized:changed:destination:)` with a String project ID. The optional last argument defaults to `IntakeDestination.reviewTypes`. Direct destinations include `.newRound(type:)`, `.newItem(round:)`, `.linkTicket(round:item:)`, `.linkItemTicket(round:item:)`, `.intake(round:)` and `.publish(round:)`.
- `MediaLifecycleDesk(client:project:round:authorized:changed:)` with String project and round IDs. Set `desk.place` to the desired `MediaLifecyclePlace` before the first read, or leave it nil. Opening a destination must never apply an action.

The authorized closure must check the current window and selection. The refresh and changed closures request a native reread. Keep each closure on the main actor. CL-865 "Bring Overview, Activity, Agents, project settings, storage and the rare media sheets to the shared version" integrates these factories after the feature modules land.

The trusted desktop v1 opening must specify `start = {surface:"administration", area}`, capability `admin_v1` and all three requests. Only the registered surface accepts them. A URL fragment cannot open administration. Every input contains `schema:"1"` and `area`. `admin_read` takes nothing else. `admin_draft` also requires `snapshot`, `control` and `values` (one JSON string object). `admin_propose` adds only `snapshot` and `control` to the common fields and requires a genuine press. For assistive input without a recognized press, use the Native alternative. The common desktop adapter checks the main frame, view, increasing request number and exact field set. Replies carry schema, area, a fresh snapshot identifier and a bounded JSON payload. Native consumes the identifier before awaiting work and invalidates it on replacement, relevant live changes or close. Never replay an uncertain proposal.

The shell loads only the matching entry and stylesheet. The Settings and Intake styles end in `-style.css`, Storage and Rounds in `-page.css`. No browser endpoint, grant, transferable handle or new owner command is part of this contract.
