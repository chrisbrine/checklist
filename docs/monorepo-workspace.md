# Monorepo workspace and build ownership

Checklist already has one root SwiftPM workspace. Keep `Package.swift`, `Package.resolved`, `Sources/<target>` and `Tests/<target>` at their current locations. The macOS products remain `ChecklistApp`, `ChecklistService` and `checklist`; their separate names are required on case-insensitive volumes. No server, Windows or Linux product is configured by this preparation.

The shipping product dependency graph is acyclic:

The first real shared package is now extracted by CL-98. See [shared modules](shared-modules.md) for its boundary, compatibility facade and migration ownership.

```mermaid
graph LR
  Core --> Application[ChecklistApplication]
  Application --> Contracts[ChecklistContracts]
  Contracts --> Domain[ChecklistDomain]
  Core --> Contracts
  Core --> Domain
  App --> Domain
  IPC --> Contracts
  App[ChecklistApp] --> IPC[ChecklistIPC]
  App --> Core[ChecklistCore]
  App --> Providers[ChecklistProviders]
  Core --> Providers
  Core --> FileAccess[ChecklistFileAccess / native C]
  Bridges --> Providers
  Service --> Providers
  Service[ChecklistService] --> Core[ChecklistCore]
  Service --> IPC
  Service --> Bridges[ChecklistBridges]
  CLI[checklist / ChecklistCLI] --> MCPServer[ChecklistMCPServer]
  CLI --> MCP[MCP Swift SDK 0.12.1]
  Bridges --> Core

  MCPServer --> IPC
  MCPServer --> Bridges
  MCPServer --> MCP
  Bridges --> IPC
  Core --> GRDB[GRDB 7.11.1]
```

Both external dependencies use exact root-manifest versions. The committed root `Package.resolved` pins their transitive revisions. Do not regenerate the lock as a side effect of moving a module. Native file previews now import the portable public preview/inspection values from the existing Core target; the app never opens the service database. This adds the App → Core build edge (and its GRDB link dependency), without a schema migration or a second persistence runtime. A future shared-package extraction can move those Foundation-only values behind the compatibility facade. Core tests also declare their existing ChecklistBridges import as a test dependency.

Bridges imports Core’s shared agent-reference formatter; Core has no reverse dependency on Bridges. `ChecklistProviders` is the Foundation-only versioned provider-plugin contract/bundled metadata and interpretation target consumed by Core, App, Bridges and Service. Native transport stays in Bridges and authentication stays in Service. See [provider plugins](provider-plugins.md).

`ChecklistFileAccess` is a small internal C dependency of Core for deadline-bounded descriptor opens. It is linked into the existing products, not a new executable, model runtime or installed service. Only its selected-root syscall walk runs in one reusable native child, with anonymous request/lifetime channels and no inherited store descriptors; relative descendant/file operations run in process, and Core retains authorization, metadata and publication authority. Core tests exercise the child boundary.

Both direct dependencies use exact root-manifest versions. The committed root `Package.resolved` pins their transitive revisions. Do not regenerate the lock as a side effect of moving a module. CL-128 adds the internal provider target and its explicit build edges; CL-173 adds the build aggregation target. External dependency pins, executable identities and runtime/data schema stay unchanged.

## Root commands

Use the installed Swift/Xcode macOS toolchain. From a clean repository checkout, run:

```sh
swift package --force-resolved-versions resolve
swift build --force-resolved-versions --target ChecklistProducts
swift test --force-resolved-versions
python3 scripts/validate-plan.py
```

The last command requires `jsonschema`; use the project's documented Python environment or `uv run --with jsonschema python scripts/validate-plan.py`. Resolution requires access to the exact pinned repositories or a complete local cache. These are build/test commands; they do not install Checklist or mutate its service data. Use a separate `--scratch-path` for concurrent disposable verification, and do not reuse a scratch directory across simultaneous builds. Production builds select the three shipping products explicitly; verification executables such as `StorageCrashProbe` remain in the test build and do not require production modules to enable testability.

App preference regression: `python3 scripts/check-app-test-preferences.py` runs the complete `ChecklistAppTests` suite, then counts test plists at three and six seconds after process exit. Any new file seen at either count fails the check; it only reads Preferences and excludes `Checklist.Workspace.*`. App-test defaults are process-local memory stores, including reopened secondary-window stores supplied through `WorkspaceWindowStorage.workspacePreferences`. Typed accessors still use the `UserDefaults` interface, but no named persistent domain is written or unlinked. This avoids Foundation/cfprefsd recreating empty plists at process exit after per-test cleanup. The child-process regression exits with retained primary/secondary defaults without teardown, then checks both paths after exit. `python3 -m unittest discover -s scripts -p test_check_app_test_preferences.py` checks the external counter's late-write failure and preservation behavior using disposable directories.

`./script/build_and_run.sh --stage --ticket CL-N` captures source, builds/signs the app and verifies its staged bundle. Stage-only modes (`--stage`, `--rebuild-stage`, `--clean-stage`) refuse to start without ticket keys: pass `--ticket KEY` (repeatable) or `CHECKLIST_TICKETS=CL-1,CL-2`. The keys go into `owner.json` next to the stage in `.local/build/<fingerprint>`; a later stage of the same capture adds its keys. Install modes record keys when given; `--install-stage` takes none. `./script/build_and_run.sh --verify` additionally replaces `/Applications/Checklist.app`, opens it and checks the service. Staging/signing and installation have effects beyond compiling and require the applicable installation authorization. The helper defaults to release; `CHECKLIST_BUILD_CONFIGURATION=debug` selects debug. It retains the prior compatible application bundle for binary rollback and does not create a database backup. Follow [self-hosting](self-hosting.md) for compatibility and store rollback rules.

The default `CHECKLIST_BUILD_SCOPE=install` reserves the next shared development version. For disposable test-only stages use `CHECKLIST_BUILD_SCOPE=test`; private-copy inspection uses `private-copy`. These local stages record version `<VERSION>.0`, ordinal `0` and `installable:false`, without reserving shared history. A combined round intended for installation keeps `install` even in its private copy; local stages cannot be promoted. See [build versions](self-hosting.md#build-versions).

Test slots reuse that verified stage without another build:

```sh
# Native caller identity must be exported; otherwise add --session-id <actual session ID>.
# --ticket KEY (repeatable) or CHECKLIST_TICKETS registers the slot store copy; create refuses without it.
./script/test_instances.py create --slot 1 --latest-stage --ticket CL-N
./script/test_instances.py start --slot 1 --headless
./script/test_instances.py check --slot 1
./script/test_instances.py status --json
./script/test_instances.py promote --slot 1 --dry-run
./script/test_instances.py destroy --all
python3 -m unittest discover -s scripts -p test_test_instances.py
```

See [test instances](test-instances.md) for the four isolated identities, backup-seeding limits and mandatory same-build backup check before promotion. `./script/build_and_run.sh --install-stage CAPTURE_DIR` verifies and installs an existing original stage through the ordinary install path. Before staging an install from a new `git archive` workspace, including a hotfix, copy the private `.local/build/signing-identity` with mode 0600. An ad hoc install-scope stage warns if the installed app is team-signed. Before stopping Checklist, `script/install_signer_guard.py` refuses a stage whose ChecklistService signing team differs from the installed one. The registered launch agent keeps the installed team's launch constraint. `CHECKLIST_ALLOW_SIGNER_CHANGE=1` permits a deliberate signer change.

`--install-stage`, `--verify` and `--install` require the exact installed app process and a healthy service reply for that build. On a same-schema install, the installer starts recovery after at most 60 seconds from the stop request if the new service fails to answer and the previous bundle is available. It gives recovery up to 180 seconds to stop the candidate, put the previous bundle back, refresh its launch agent registration and verify a healthy reply. Within that budget, shutdown allows up to five seconds after SIGTERM and five more after SIGKILL for matched candidate processes. It checks and stops newly started candidate processes in at most one extra pass. If a candidate survives SIGKILL or keeps restarting, both bundles stay in place. If the reopened app's service gives no healthy answer in 20 seconds and launchd still shows a nonrunning or absent job, recovery can refresh the registration and reopen the app up to twice. Recovery exits non-zero and reports the measured outage or elapsed time without a healthy answer. For a store upgrade, the installer keeps the upgrade wait and guides the operator to the protected pre-upgrade generation on failure. See [failure and rollback](self-hosting.md#failure-and-rollback).

Every test slot starts with native relays off, including slots seeded from a live
backup. Notes save for pickup; the Claude peer relay, Codex app queue and native
wake routes do not contact copied conversations. `status` (text or `--json`)
reports `slot_relays: "off"` and `allow_synthetic_relays: false`. Older slot
metadata without the option also means off. While the slot service runs,
`status` shows the service's own `service_info` relay state
(`slot_relays_source: "service"`); a slot that runs a build from before CL-429
shows `unknown` with a note, because such a build can relay whatever
`slot.json` says (CL-431).

For an explicitly authorized synthetic-session relay check, opt in at creation
or while starting a stopped slot:

```sh
./script/test_instances.py create --slot 1 --latest-stage --ticket CL-N --allow-synthetic-relays
./script/test_instances.py start --slot 1 --headless
# Or opt in when starting an existing stopped slot:
./script/test_instances.py start --slot 1 --headless --allow-synthetic-relays
```

The option persists in `slot.json`; the service launch gets
`CHECKLIST_SLOT_RELAYS=synthetic`, and status reports `slot_relays: "synthetic"`.
The default launch explicitly sets `CHECKLIST_SLOT_RELAYS=off`, regardless of
the caller's environment. Synthetic mode permits only sessions first registered
in this slot's current store, bound to its slot number, canonical registration
store root and store incarnation. A session copied from a seed stays ineligible
after reconnecting. Starting with `--no-allow-synthetic-relays` resets the saved
option to off. Changing the policy requires a stopped slot; a start command
refuses a policy change while its service is registered. This option grants no
permission to enroll or contact a real conversation.

## Captured build lane and timing

`ChecklistProducts` is a build aggregation target. It depends on `ChecklistApp`, `ChecklistService` and `ChecklistCLI`. One `swift build --target ChecklistProducts` builds and links all three shipping executables. The helper reads `--show-bin-path` once before compilation. It removes only final shipping executables and resource bundles from that output directory, retaining objects and module caches. This prevents a changed manifest or group from reusing a stale final product. It does not build the storage crash or CLI input probes for a shipping stage. SwiftPM's normal build-manifest cache stays enabled. Release remains the default configuration and retains `-O`. Release stages explicitly select `--build-system native` with `-Xswiftc -no-whole-module-optimization -Xswiftc -incremental -Xswiftc -enable-batch-mode`, so unchanged per-file objects and dependency records can be reused. The current Swift Build engine still plans whole-module dependency outputs when these compiler flags alone override release mode; that combination fails with missing dependency files. Native SwiftPM supplies the matching per-file output maps. Debug keeps the toolchain's normal defaults. Requalify this explicit engine selection when upgrading SwiftPM.

The immutable capture remains the build authority. Under `.local/build`, each toolchain/configuration/build-flags/signing profile has a stable `lane-<toolchain-id>/source` path and a separate `swiftpm-<toolchain-id>` scratch path. `script/build_support.py` copies only the verified capture into that lane. It preserves unchanged file bytes and timestamps and removes stale inputs. It checks the complete lane membership, bytes and executable modes against the capture before and after compilation. Extra inputs, symlinks and changed files fail the build. Later checkout edits are reported as provenance and never enter the lane. The toolchain identity includes the selected build engine and every compiler argument; `capture-manifest.json` also records `swift_flags`. A flag change creates a new fingerprint, lane and scratch path rather than reusing outputs from another recipe.

The existing `.local/build/.build-lock` covers capture, lane synchronization, compilation, staging, signing, verification and installation. A second invocation in the same checkout fails before touching the lane or scratch directory. The helper does not queue builds. Ordinary exits and HUP/INT/TERM release the lock even if generated-output cleanup fails; cleanup errors are reported and make an otherwise successful run fail. Uncatchable termination still requires stale-lock reconciliation. Different checkouts have separate build roots. A stale lock requires reconciliation; do not remove a live build's lock or share its lane manually.

`<fingerprint>/build-verification.json` records signed executable hashes and `timing`. The timing record contains total seconds, UTC start, start/end load averages and `phases`. The phases are `capture`, `compile`, `stage`, `sign`, `verify` and `install`. Each phase records seconds and a completed or skipped status. Executed phases also record their start/end load averages. Compile includes lane synchronization, compilation and linking, the binary-path query and the post-build lane check. Compiler and linker times are not independently available from this aggregate receipt; do not report the aggregate as compiler-only time. Verify covers staged signing, icon and captured-source checks. Install covers the existing bundle copy, quiescence, replacement and signature check. Native launch and installed-service qualification follow that installation receipt.

A stage-only run records installation as skipped. Reusing an existing verified stage records compile, stage and sign as skipped. `build-timings.jsonl` retains timing snapshots for repeated uses of a capture. Install modes also copy the timing record into `.local/build/last-install.json`. These records measure elapsed time under the reported host load; they do not control contention from other projects. The first CL-173 change landed in `61aa4b5`; use its parent `0219e5eb209887c7474aa73f0e3228c9db3da673` as the formal pre-ticket baseline. The later `a9c998d` already contains the stable-lane and aggregate-build changes, so its comparison with `e4ec087` does not measure the whole ticket. Complete comparable-load medians of three, including clean-build parity, remain an independent qualification step. Development single runs and fixture checks do not complete that gate.

### Repeatable quiet-window measurements

`--stage` can reuse a completed verified bundle. `--rebuild-stage` deliberately
compiles and stages again for the same capture, retaining the lane and compiled
objects. `--clean-stage` additionally runs `swift package clean` against only the
selected lane's scratch before compilation. Both modes stop after verification;
they never install or open an app. A rebuild preserves the prior stage until
its replacement passes verification. Copied bundle resources gain owner write permission before signing, and
removal restores owner write only within generated stages (including older
read-only stages). Immutable capture bytes and modes stay unchanged. Capture,
compile, assemble and sign have named shell functions for later
version/cleanup hooks; the existing timing phases remain unchanged.

The measurement runner forces `CHECKLIST_BUILD_SCOPE=measurement` for all warmups and measured builds, including clean runs. Scope participates in capture identity while matching toolchains/configurations retain their warm compilation lane. Its local stages consume no shared version or build ordinal and cannot be installed.

Use `script/measure_build_times.py` in an **exclusive private, already-warmed
checkout** of the staged combined build, during a quiet window. Do not run it in
the shared checkout or concurrently with other builds. It temporarily appends a
comment to one Core or App Swift file and restores original bytes and timestamps
on success or ordinary failure. Saved `originals/` bytes in the evidence folder
allow recovery if the runner is killed. Each of the four cases (unchanged, Core change,
App change, clean) runs three times, each preceded by an unmeasured baseline
warmup. A no-change run uses `--rebuild-stage`, so a cached stage cannot masquerade
as a fast compile. The clean cases deliberately discard that helper lane's
compiled outputs, leaving its dependency checkouts and immutable captures in
place. Do not point these clean runs at an implementation pass's warm build slot.

```sh
CHECKLIST_BUILD_CONFIGURATION=release CHECKLIST_SIGN_IDENTITY=- \
  python3 script/measure_build_times.py \
  --checkout /private/tmp/checklist-measure-after \
  --output /private/tmp/checklist-times-after --label after-EXACT-REVISION \
  --source-fingerprint <captured-round-source-fingerprint> --ticket CL-N \
  --allow-source-edits-and-clean
```

The runner marks the output root with the owning native session, label/purpose, required exact `--source-fingerprint` and required ticket keys (`--ticket`, or `CHECKLIST_TICKETS`) before saving originals or building, and passes the keys to every measured stage. If no native ID is exported, supply `--session-id <actual session ID>`; exported identities cannot be overridden. Keep failed outputs protected for inspection. Mark any separately created enclosing qualification run and warmed checkout at creation too, before source/store copies. After preserving the evidence externally, only the owner releases a disposable run; released obsolete fingerprinted runs under `~/Library/Caches/ChecklistQualification` are eligible for whole-run Trash retirement, while the latest installed round stays. An unmarked run can retire whole after seven days without metadata changes if no process currently uses it. The usual workspace, Git, link and installed-round checks still apply. See the [root marker procedure](../skills/checklist/references/driven-sessions.md#scratch-cleanup-and-cache-settings).

If a shared Swift build-slot wrapper applies, run the entire Python command
through that wrapper so its child Swift commands remain in one reserved slot.
The runner requires the two measurement modes above; for an older comparison
revision, backport only these stage-control hooks, preserving its original
compile recipe. Use separate warmed before/after copies with the same toolchain,
configuration and signing selection. Keep both `results.json` files and all raw
logs. Results include 12 measured runs, 12 separately recorded warmups, medians,
start/end load averages, phase receipts, source fingerprints and restored input
hashes. Compare the matching cases only at comparable load; the runner does not
assert the quarter-time target or clean-build parity automatically. No complete
before/after timing comparison was run during the parallel Pass 2 work.

## Complete local package inputs

`Packages/ChecklistShared` contains the first real Domain, Contracts and Application extraction. The root declares `.package(path: "Packages/ChecklistShared")`; target dependencies explicitly name its real products. A local package may depend on other complete local packages under `Packages`, including nested directories. Every source needed by a local path dependency must stay within the captured root; external paths, symlinked packages and nested repositories/submodules are not supported substitutes for captured inputs. No empty package/platform scaffold is required now.

The accepted extraction direction is Domain ← Contracts ← Application. Shared targets must not depend on the root application, GRDB, SwiftUI/AppKit, XPC, credentials, filesystem/process authority or native adapters. Local persistence/native adapters implement application interfaces, and the service composes them. Extract one real command family at a time behind the existing compatibility facade, retaining transaction, wire/hash and provenance behavior. CL-98 creates these initial modules with real root consumers; this extraction proves no non-macOS product support.

`script/build_input_inventory.py` defines the single inventory used before capture and after build. Its own bytes, the build helper and the stage- and installed-verification helpers are inputs. It includes the complete `Packages` tree: root and nested manifests, manifest variants, lockfiles, Sources, Tests, resources and other authored package/contract inputs. In the working Git repository, tracked files remain included even if a later ignore rule matches, and nonignored untracked files are included before staging. Git applies ignore exceptions exactly. The inventory adds no generic `cache` or `build` directory exclusion; actual Git ignore rules still apply.

Package-local `.build`, `.swiftpm`, `.local` and `__pycache__` components are private build/workspace metadata, not authored package inputs. `.DS_Store` remains excluded. Git-ignored untracked material is omitted. Do not place required source/configuration in these reserved metadata directories or rely on unrecorded per-user resolution/mirror settings. The top-level private `.local` tree is not an input root. Both helper bootstraps execute an explicit namespace compiled from already-read source bytes, bypassing cached bytecode. Initial capture matches that executed buffer's hash to its inventory entry. The immutable copy contains no `.git`; verification checks the already-read buffer against the manifest hash, executes that same buffer, then hashes complete allowed input membership against the manifest without consulting current-checkout ignore rules. Source edits after capture are reported separately, not compiled into the captured build.

The service's independent enrolled-repository capture already inventories tracked and nonignored untracked package files generically. It continues to reject submodule pointers and preserve its complete-source limits and checks. Build ownership does not replace that task/review evidence or its authority checks.

## Preserved native and data boundaries

The captured root remains the SwiftPM build authority. Existing staging still copies the three products into `Checklist.app/Contents/MacOS`, SwiftPM resource bundles into `Contents/Resources`, and both `org.checklist.service.plist` and `org.checklist.coordination.plist` into `Contents/Library/LaunchAgents`. Application ID `org.checklist.app`, helper identifiers, Keychain/bootstrap checks and the default `~/Library/Application Support/Checklist` data root are unchanged. No source move, migration, reset or schema change is part of this preparation.

Disposable local-package checks establish inventory/fingerprint/captured-build behavior. A later promoted target still needs the normal root clean resolve/build/test, exact installed helper/resource/signing checks, existing-data readability and independent review; an isolated fixture is not installed-app qualification. Roll back this preparation by restoring the previous inventory/helper and documentation together. Do not delete data or change executable identities to roll back build ownership.

## Local build and hand-in cleanup

After a successful installation (and installed checks for `--verify` and
`--install-stage`), `build_and_run.sh` releases its build lock and starts an
explicit background `post_install_cleanup` step, printing its PID and
`<capture>/post-install-cleanup.jsonl` report path. Cleanup acquires its own build
lease; a concurrent builder makes it refuse safely. Installation returns without
waiting for this build cleanup, and interactive modes do not hold its lease. Read the report
summary before treating retirement as complete; startup/refusal errors are in the
same log. No schedule or persistent worker is created. Cleanup moves obsolete
capture `source`, staged app, binaries and per-capture build outputs to the Trash, retaining the installed and immediate
previous captures. All receipt files, timing history and unknown files remain in
the older capture directories. It also retires legacy `swiftpm-<id>` scratch
without a paired `lane-<id>/source`. Paired lanes for every configuration remain
warm. Stage-only and failed install runs do not retire anything. Cleanup failure
is logged without turning a successful install into a failed installation.

Each install is a round boundary (CL-359). After handing back the build lease,
the hook calls `clean_builds.post_install_release` in the install foreground,
even if the separate build cleanup cannot start. The Checklist CLI finds the
native session through parent processes. The call uses the actual installing
session from `CODEX_THREAD_ID`, `CLAUDE_CODE_SESSION_ID`, `CLAUDE_SESSION_ID`
or `CHECKLIST_SESSION_ID`.

The release phase has a two-minute hard limit, including discovery and marker
writes. Service readiness may use up to 60 seconds within the 90-second
readiness and ticket-status budget. A scoped refusal such as
`NATIVE_SESSION_MISMATCH` keeps its original code. Use the registered project
checkout as the caller workspace, or set `CHECKLIST_WORKSPACE` to that checkout.

Mark a folder for automatic ticket release with `--project-id UUID` and
`--ticket-id KEY=UUID` for each registered `--ticket KEY`. Install and manual
apply re-read the project, immutable ticket ID and status at the staged rename
gate, including for explicit owner releases and genuine nested registrations.
Each ticket must be Done or Canceled. A reopened ticket, unavailable status
or changed marker keeps the folder. The service read and filesystem rename
are separate observations.

Re-mark an unresolved ticket registration to supply exact project and ticket
IDs. A ticket-free manual owner release from d709732 remains eligible when
the owner, directory and marker checks pass. Unmarked folders stay outside
install apply.

An owner release publishes a replacement marker atomically. Only the exact
marker and directory observations from an uncontested write can preserve the
previous quiet time. Release checks the marker stamp, directory activity
events and the direct entries around the exchange. A directory touch restarts
the quiet period. A competing marker edit or interrupted exchange keeps the
workspace for inspection. macOS can coalesce directory write events. A
transient entry that appears and disappears within the exchange can leave the
same event and entry set as the exchange alone.

Apply has a 20-minute hard limit and reserves time to settle pending moves.
It keeps the installing checkout and a separately supplied stage checkout.
During a promotion it borrows the parent's validated publication descriptor.
The separate background build cleanup releases its copy of that descriptor.
A two-minute report pass checks the original source names and reconciles
interrupted runs from their journal intents and rename receipts. A separate
two-minute pass measures Trash. Each pass reports its own timeout. A missing
source by itself cannot prove a rename. Read `scratch_receipts_complete` and
`unresolved_scratch_moves` for gaps, including the observed staged path and identity.
If sizing fails or the scratch roots change during sizing, `retained_complete`
is false and `over_budget` stays unknown. A damaged stage journal prevents
uncertain retirement. Read-only large-folder reporting still runs.

The `post_install_release` JSON report includes release and apply status,
logical bytes moved, verified move receipts, Trash measurements, and a reason
for each retained session folder over 1 GB when sizing completes. Retry with
the same bounded entry from the installing session. Cleanup status is recorded
separately from the install result. A failed lease handback preserves the lock.
If timing-file cleanup fails after verification, the installer reports the
path and preserves the successful exit status. Bounded background build cleanup emits
its receipts into the append-only capture log. `clean_builds.post_install`
continues to run the build cleanup and ticket release for manual use.
A fingerprint folder without a readable `capture-manifest.json` (for example an
old capture that holds only `build-info.json`) is kept and reported with the
reason `no capture manifest`; it does not stop the build cleanup.
Build outputs move in one native Trash batch (45-second transport timeout), with
individual destinations/errors and confirmed logical-byte totals. A failed batch
can have successful individual moves; those receipts remain in the report. Only
a selected read-only directory root gains owner write permission for the move;
its nested directories, files, parents and every retained capture keep their
permissions. A failed move restores that root’s original mode. SwiftPM scratch
may contain relative or absolute symlinks whose immediate and resolved targets
remain inside that same scratch folder. External, cyclic or unresolved links
retain the entire scratch folder and report the offending link path. No external
target exceptions are currently needed or allowed.

For leftover builds, hand-ins and idle slots, run from the project checkout:

```sh
python3 script/clean_builds.py --preview
# Save and inspect the per-item JSON report, then within the authorized scope:
python3 script/clean_builds.py --apply
```

Use `--only builds|evidence|slots` to bound the pass and repeat `--keep PATH` for
assigned slots, unfinished hand-ins and retained qualification copies. Manual
build cleanup takes the same `.build-lock` as the builder; a held lock refuses
cleanup. Preview, apply and the post-install hook share `clean_scratch.py`'s
workspace marker protection: an unreleased `.checklist-workspace.json` at an
item's root, below it or above it keeps the whole item. Malformed, unreadable or
linked markers also keep it and report why. Released markers remove only their
own protection; all other safeguards still apply. Unmarked legacy persistent
workspace names remain protected by the shared migration guard. Apply rechecks
markers before moving evidence, build outputs or slots.
The installed bundle and newest unambiguous `.Checklist-previous-<timestamp>-<pid>.app`
bundle identify the installed and immediate previous captures, even when a private
integration copy performed the install and the checkout's `last-install.json` is
stale or absent. An unreadable identity or ambiguous newest rollback bundle retains
every build. A matching receipt that names a missing/unreadable predecessor also
retains every build instead of substituting an older surviving bundle. A newer
rollback bundle supersedes that receipt, including a same-fingerprint reinstall
from another copy. With no rollback bundle, only a matching install receipt
explicitly recording no predecessor permits retirement; an unavailable
predecessor retains builds.
Captures used directly by running processes, or identified by running Checklist
bundles (including test-slot and renamed app bundles), remain intact. Unknown
build layouts are kept.

Every new folder is registered with its ticket keys when it is created (CL-359),
and the creating tool refuses a folder without keys:

| Folder | Creating tool | Record |
| --- | --- | --- |
| Work folder | `clean_scratch.py --mark PATH --purpose TEXT --ticket KEY` | `.checklist-workspace.json` `tickets` |
| Build folder | `build_and_run.sh --stage --ticket KEY` | `.local/build/<fingerprint>/owner.json` |
| Slot store copy | `test_instances.py create --ticket KEY` | `slot.json` `tickets` and the slot marker |
| P321g owned store copy | `prepare_p321g_copy.py SNAPSHOT RUNTIME --ticket KEY` | `RUNTIME/owner.json` (kind `qualification`), written before the copy |
| Qualification cache | `measure_build_times.py --ticket KEY`, or `--mark` of a manual run | marker `tickets` |
| Evidence folder | `script/evidence_folder.py new --ticket KEY NAME` | `.local/evidence/NAME/owner.json` |

Each `--ticket` is repeatable; `CHECKLIST_TICKETS=CL-1,CL-2` supplies the keys
when no `--ticket` is given. `scripts/test_store_copy_registration.py` fails when
a script under `script/` copies `database.sqlite`, `checklist.sqlite` or a
`managed/` tree, or calls a slot store-copy helper, without `requested_tickets`
and an owner-record write. `evidence_folder.py new --existing NAME` registers an
evidence folder that already exists, and `evidence_folder.py register --kind KIND
PATH` writes or extends `owner.json` in another folder. A later registration of
the same kind adds keys; another kind is refused. `clean_builds.py` reads
`owner.json` first: when it is present, its tickets alone decide, before
`files.json`, `cleanup.json` and the folder-name fallback below. A registered
store copy under `.local/evidence` retires whole. Each report row carries
`registration` (`owner.json`, `slot.json`, `shared_cache`, `container`, `invalid`
or `unregistered`) and `tickets`; the summary line lists `unregistered_count` and
the unregistered paths. An `invalid` (linked, oversized or malformed) record keeps
the folder. Shared SwiftPM scratch and test-selection caches serve every ticket
and are reported as `shared_cache`. Build captures keep their existing
installed/previous and running-process rules; their ticket keys are reported only.

Evidence ownership is a tree boundary (CL-368). A direct `owner.json`, a
`files.json` ticket declaration, a `cleanup.json` `tickets` declaration, or an
explicit ownership header in the enclosing runner's `report.md`/hand-in
`notes.md` owns its descendants. Discovery stops at that enclosing hand-in;
`r58g/report.md` declaring `CL-344: 1 NOT SHOWN, ...` therefore keeps
`r58g/alternative-CL-275` with CL-344, even if its fixture file names name other
Done tickets. Direct `owner.json` decides alone. Legacy manifest ownership keeps
the conservative union with its folder/file names. Explicit report ownership
accepts `Ticket: CL-N`, `Tickets: CL-N, CL-M`, or leading `CL-N: PASS`, `FAIL`,
`NOT SHOWN`, `NOT RUN` or `PARTIAL` summaries in the first 30 lines; arbitrary
mentions and test-case prose do not establish ownership. Unreadable metadata
retains the enclosing tree.

Without authoritative metadata, a folder-name owner includes every ticket named
in its descendant file/folder names **and every enclosing folder name**. Apply
keeps it unless all those tickets are Done or canceled, and the report explains
the name-only gate. The gate also includes every `CL-N` that a report or notes
file (a `.md` file whose name contains `report` or `notes`) mentions, in the
folder or any enclosing folder, when no explicit owner applies (CL-368). A report
with a heading such as `## CL-361 "Title"` or a line such as `CL-344 and CL-345
results below.` declares no owner, so its child stays until those tickets are Done
or canceled. Nested file names or mentions alone never establish ownership. Untagged
containers and their logs stay; their separately scoped ticket children may
retire. All older `files.json` shapes remain supported: entry lists,
`{"files": [...]}`, `{name: {...}}` maps, and `ticket` (string/list) or `tickets`
on an entry or at the top level. A `cleanup.json` without `tickets` is a receipt,
not an ownership declaration. Unknown or unreadable ownership remains kept.

The one-time legacy registration tool is read-only by default and uses explicit
runner/hand-in declarations rather than guessing from names:

```sh
python3 script/register_legacy_evidence.py --repo "$PWD" > legacy-registration.json
# Add --read-statuses to say what cleanup would do with each folder (read-only).
# Inspect proposed and unresolved rows; within explicit registration authorization:
python3 script/register_legacy_evidence.py --repo "$PWD" --apply legacy-registration.json
```

The plan lists attributable enclosing folders and unresolved folders for an owner
decision. Registered owners cover their descendants; store/source/managed trees
are not separately discovered. Apply verifies the root, every source SHA-256 and
the current ownership before writing any proposed `owner.json`, then rechecks
immediately before each write. Changed sources or existing registrations refuse
the saved plan. It never retires data or writes unresolved records; a plan alone
does not imply registrations were applied.

An unresolved row whose `report.md` or `notes.md` names a ticket in its first 8
lines also carries an `attribution` proposal: the tickets and the lines that name
them. Apply never writes that proposal; it needs a decision or a report that
declares the owner. `attribution_proposed_count` and `unattributed_count` count
these rows. With `--read-statuses` or `--status-file`, each row gets a `cleanup`
field: `moves_to_trash` or `kept` with the reason, computed from the same hand-in
discovery and ownership as cleanup, and `if_attribution_registered` for a proposal.
`cleanup_counts` totals them. Only these options read from Checklist, and only
ticket statuses.

Every owning ticket must have `status_category` `done` or `canceled` (CL-359); open, missing,
ambiguous or unreadable statuses retain the evidence. The default status reader uses only
`project_resolve` and paginated `task_list` calls through the installed CLI, with
its cwd set to the project folder. It never reads the live database directly.
Alternatively, supply `--project-id ID --status-file PATH` with an explicit
`{"project_id":"ID","tasks":[{"key":"CL-10","status_category":"done"}]}`
list. This is an operator-supplied status snapshot; refresh it before applying.

Stale Trash references (CL-447): the build pass reads `build-info.json` of each
app bundle that a process path names, to keep that bundle's capture. `test_instances.py
destroy` moves a slot folder to `~/.Trash`, and a process path can name that
bundle after the Trash lost the bundle or its `build-info.json`. The pass reports
each such bundle as one line and continues:
`{"action": "stale_trash_reference", "kind": "running_bundle", "path": "<bundle>", "bytes": null, "reason": "..."}`.
The reason says whether the bundle or only its `build-info.json` is gone. The
line does not change the exit code of `--preview` or `--apply`. Every other read
error still gives `kept_error` and exit code 1: a bundle outside the Trash without
`build-info.json`, and a Trash bundle whose `build-info.json` is unreadable or invalid.

Evidence notes (CL-359): `--evidence-notes PATH` writes one JSON line per owning
ticket for each evidence folder that retires. The note gives the folder name, file
count, logical bytes, the SHA-256 of each `notes.md` and `report.md`, the
`files.json` hand-in paths, the owner basis and the names of the files attached
to the ticket (read-only `attachment_list`, with task IDs from the same batched
`task_list` status read). The preview reads all statuses in one batched read,
reads attachments in parallel and runs the `du` sizes while it inspects the
folders; apply reads each status again before a move. The notes file is written for
every eligible folder even when another folder reports `kept_error`; the exit code is
1 only for a real failure (status, process or file read, or a move). With `--apply --post-notes`, the
command sends each note to its ticket with `message_send` (an agent action) before
the folder moves. If a note fails, the folder stays and the run reports an error.
Evidence of open tickets stays.

An unmarked round folder with its own `.build` can still hold independently
registered workspaces (CL-524). When the cache is the parent folder's only
private-copy indicator, scratch cleanup previews marked children and unmarked
children with private-copy layouts. It keeps unmarked children until the
seven-day idle rule applies. A protected child can stay while eligible siblings
move to the Trash. The parent cache, loose evidence and unrelated subfolders stay. Each
workspace depends on the round directory's identity, directory metadata within
its shared build caches and build identity receipts outside the independently
discovered workspaces. A shared receipt for the installed or immediate rollback
build keeps every workspace in the round. Loose log creation and rotation and
writes inside marked sibling workspaces leave these shared checks unchanged.
Regular files directly in a scratch root are reported as
`loose file at scratch root; retained` in preview and apply.

Apply prepares same-volume Trash destinations in bounded groups. Before staging
each path, it rescans the shared scope and checks the planned inventory,
permissions, markers, keeps, release state, installed identities and process use.

Apply renames an idle path to a hidden `.<name>.checklist-retiring-<id>` name
in the same parent. It walks the full checkout under that name and compares
each entry with the plan. It rechecks the markers, keeps, release state,
installed and rollback fingerprints, and the round's shared scope. An early
staged process sample can refuse a busy workspace. Apply confirms the workspace's
own inventory, then rescans the shared scope for cache changes and new receipts.
Each shared scan closes the walked directories in reverse order, with the
round root last. It compares the scoped listing first, then re-reads receipt
bytes and re-stats the tracked entries in that directory. Receipts and shared
cache directories use the full device, inode, mode, size, mtime and ctime
stamp. The round root uses its device, inode and mode.
The listing compares every name in shared caches and receipt and cache names
elsewhere. Ordinary cache payloads contribute their names. The cache directories
contribute their metadata stamps.
At every listed directory it also checks for newly arrived child directories,
including empty directories and populated trees published by rename. It treats
new symbolic links as possible directory arrivals without following them.
A discovered workspace stays outside the shared walk while its directory
device and inode and its marker's identity and bytes match discovery. The
check opens the directory and marker without following links. A replacement,
removal or marker change stops the round's pending move. An older private copy
discovered by layout keeps its directory identity and its original marker
absence. During staging, the staged path carries the workspace identity and
the old name must be vacant. If a new occupant prevents restoration, cleanup
keeps both and reports the staged path. Ordinary loose files outside shared
caches and writes inside a workspace with a stable identity can continue.
Build identity receipts keep their checks. An ordinary shared directory can
disappear if it held no tracked shared dependencies.

Apply completes staging and preflight before the final gate. Every check in
the gate takes a fresh observation. Whole workspaces and partial moves use
the same order.

1. Re-read the status of every bound ticket.
2. Verify any retained counterpart against current files.
3. Check the shared build cache, receipts and workspace markers again.
4. Compare the staged tree with the plan using names, device and inode, size,
   mode and metadata stamps.
5. Sample current process use for this workspace, including open files and
   current directories. Dispatch the prepared exclusive Trash rename at once.

The whole final gate is the window in which changes can go undetected.
A change to any checked object after its observation can escape detection
before the rename returns, even while a later check runs. The report lists
each move and its `final_gate_ms`, from the start of the ticket check to the
return of the native rename. `residual_window_ms` measures the part from the
start of the final process sample to that same return. A receipt recovered
only from the stage journal has neither measurement. A moved folder remains
restorable from the Trash until the owner empties it.

If a check fails, apply attempts an exclusive rename back to the original
name and reports the reason. If the original name is occupied, apply keeps
both entries and reports the stage. A later cleanup checks the root and
descendants of each candidate. Marker-held preview also walks those entries.
A recovery row reports the current `recovery_path` and `recovery_provenance`.
`recovery_entries` lists every matching path when several entries are held.
Cleanup matches an open intent by device, inode, entry type and birth time.
The source parent's device, inode and birth time anchor name-based proof.
An ancestor rename preserves that parent identity. A file with more than
one hard link holds as `unverified` at every matching path in the scan.
Links outside the scan count too. A source, stage or destination name
cannot settle a linked intent. Directories keep their name-and-identity
rules because their link counts include structural links.

Before staging, cleanup writes and syncs the intent and nonce to the
caller-owned `.checklist-scratch-stages.jsonl` journal beside the
publication lock. When a matching file has exactly one link, a match at the
recorded stage name is `recorded`. The matching original name with a
vacant stage name establishes an unused or restored entry. When neither
name matches, a single matching entry in that parent holds as a renamed
stage. An intent with no match remains open and does not add a hold.

Preview makes no journal changes. At each terminal journal write, apply
refreshes the identities and link counts at the recorded source and
staging names and the recorded Trash destination, if present. It uses
no-follow stats and reads the matching entry last. A rename that already
succeeded still leaves the intent open if the file is linked at the
closing check. Apply checks unused and restored intents the same way.
For a carried entry it checks the relocated names and the enclosing
move or rollback. Earlier inventory stamps supply candidate paths.
Only the current observations can prove closure.

The journal check narrows the observation interval before the terminal
write. It does not lock out unrelated filesystem writers. Older records
without the required identities and entries or parents without birth
time still use the reserved-name fallback.

After checking a linked file's origin, remove the confirmed extra link
or the verified fixture file through the usual Trash workflow. A link
parked in the same-volume Trash still counts until that link is removed.
Renaming a verified fixture outside the reserved format clears its
reserved-name hold. While multiple links still match an open intent,
cleanup continues to hold them under the link rule.

A reserved-format name with no matching identity remains held as
`unverified`. Earlier genuine stages and fixture names share that format.
After checking that an entry is a fixture, move it to the Trash or rename it
outside the reserved format. Other workspace checks still apply. Staging
occurs beside the selected source, with a basename-free fallback for long
names. A qualifying move uses a unique final same-volume Trash destination.

Scratch apply and Checklist identity publishers take an exclusive advisory
lock on `~/Library/Caches/ChecklistQualification/.checklist-publication.lock`.
Apply takes the lock before planning and releases it after the last move or
restore. A second apply must also wait. After two seconds of contention, apply
reports a refusal and the recorded holder when available, then exits without
moving any paths. Preview proceeds without taking the lock.

The build script holds the lock while it publishes the source capture and while
it assembles, stamps and publishes the staged app and its receipts. Compilation
runs between these sections. Installation holds the lock across the stop, the
replacement and any recovery, until the installed and rollback identities are
final. Slot promotion passes its lock to the installer. Standalone bundle
stamping, rollback retirement and fingerprinted qualification markers use
the same file. Leave the lock file in place between operations.

Cooperating publishers can publish before apply plans or after apply releases
the lock. The lock orders those operations by when they acquire it. Inside
each listed directory the closing listing detects shared entry arrivals during
the walk. A writer that bypasses the lock can still change state after its
last observation and before the rename. New names are observed in the closing
listing. Existing receipt and cache metadata is checked immediately afterward.

A process can open a path after the final observation samples its process
entry and before the rename completes. Closing that interval requires kernel
coordination between open and rename. The 28 November 2026 fixture measured
the native `lsof` and `ps` observation and the exclusive rename for each path.
The tools expose command return times. The time each process entry was read
is unavailable. These historical measurements predate the final gate.

| Fixture path | Payload files | Load before sample → after rename | Sample start to return | `lsof` return to rename completion | Sample return to rename completion | Rename syscall |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| Selected file | 1 | 58.48, 42.13, 47.19 → 58.48, 42.13, 47.19 | 1,587.922 ms | 679.908 ms | 8.061 ms | 0.212 ms |
| Whole workspace | 1 | 56.84, 42.06, 47.13 → 56.84, 42.06, 47.13 | 1,428.888 ms | 680.280 ms | 5.040 ms | 0.299 ms |
| Whole workspace | 1,000 | 54.77, 41.88, 47.04 → 54.77, 41.88, 47.04 | 1,838.190 ms | 806.855 ms | 7.965 ms | 0.710 ms |
| Whole workspace | 12,000 | 53.34, 41.80, 46.98 → 52.12, 41.73, 46.93 | 2,270.043 ms | 972.406 ms | 57.896 ms | 4.304 ms |

On 28 November 2026, the read-only p11 preview took 30.908 s on the base
and 35.449 s with staged cleanup. Both runs reported 46 retained workspaces
and zero eligible paths. Preview runs no staging checks. The median apply
time in three paired runs on six generated workspaces and 2,500 shared
cache files was 0.376 s on the base and 1.563 s with staging. The fixture
injected empty process samples. The number of samples rose from 9 to 15,
so the fixture isolates the filesystem work from native process scan time.

See the
[scratch cleanup procedure](../skills/checklist/references/driven-sessions.md#scratch-cleanup-and-cache-settings).

Size budget (CL-359): after scanning, `clean_builds.py` and `clean_scratch.py`
emit a `size_report` JSON line. It gives the `du -sk` sizes of the session scratch
folders, `.local/evidence`, `.local/build` and
`~/Library/Caches/ChecklistQualification` (a `--only` run reports only its own
group). Above `--budget-gb` (default 50, or `CHECKLIST_CLEANUP_BUDGET_GB`), the run
also writes a `WARNING: CLEANUP BUDGET EXCEEDED` line to stderr. A new `--mark`
uses the same budget. Over budget, it returns `OVER_BUDGET` with the ten largest
retained folders and their reasons. Use `--allow-over-budget --reason TEXT`
to register a needed workspace and record why in its marker.

`--preview` and `--release-done` include the size, age and `mark_command` for
unmarked folders larger than 1 GB. Set `CHECKLIST_TICKET` to the actual owning
ticket and run the reported command to adopt a folder before it ages out.
Append `--project-id PROJECT_UUID` and `--ticket-id KEY=TICKET_UUID` to bind
known ticket identities for automatic release.
An unmarked session folder or qualification run can move whole after seven
days without metadata changes and a fresh process-use check for open files and
current directories. Only current open files and current directories protect
against process use. A process that has exited leaves no observable history
of its use. An unmarked source archive without `.git` metadata can contain
edits the check cannot see. The seven-day rule can move the entire folder to
the Trash, where the owner can restore it. Mark persistent workspaces at
creation, as required by AGENTS.md. Git metadata, hidden index entries and
unrecoverable local refs or stash keep the affected checkout. Shared round
containers and legacy persistent workspace names keep their protections.
Foreign session scratch requires an explicit owner release.

Resolve the canonical SwiftPM path through `clean_scratch.py --worker-debug-path
WORKSPACE` before a managed worker build or test. Run the check from the owning
session and pass the result as `--scratch-path`. For assigned slots, hand off
the verified path to the worker. The canonical path is `<workspace>/.build`.
An existing alternate `src/.build` causes a layout refusal while the held marker
protects the workspace. A safely released registered stage can retire an
independent duplicate while preserving the canonical cache and release lane.

Mark the workspace that stages a release with `--mark --stage`. Ordinary
workers can shed rebuildable release lanes at `src/.local/build`. A copied
capture needs a matching counterpart in the retained checkout with the exact
captured source and canonical manifest. Apply verifies an app counterpart's
signature, receipt freshness, binaries and resource inventory, including both
bundled LaunchAgent plists. Independent nested receipts receive their own
fingerprint checks. A recognized build receipt with missing or invalid
identity retains the affected workspace. Qualification roots
retain the installed and immediate rollback fingerprints.

`trash_bytes` reports the verified current allocation of recorded scratch,
build, evidence, test-slot and obsolete-bundle cleanup moves. Standalone and
install cleanup record native move destinations, including alternate stage
checkouts and both bundle retirement modes. Slot destroy records the slot
and its saved application state. The report verifies each destination's
identity and measures its current allocation. Restoring or emptying a
recorded item removes its bytes from the total. A destination recorded in
both the install log and the ledger counts once.

Bundle, build, evidence and slot cleanup record an intent before staging
the source. An exclusive rename to an adjacent stage binds the verified
entry. Cleanup prepares a same-volume Trash destination before the
final gate. Scratch, build, evidence, both bundle modes, and slot and
saved-state destroy use the same gate for each native Trash rename.
It reads bound ticket status where applicable, checks the route's
protections, compares the entry set with the plan, and samples processes
against both names and the verified device and inode. It then renames
in the same process. Each move reports `final_gate_ms` from the start of
that gate through the rename return. `residual_window_ms` measures the
last process sample through the return. Earlier candidates can wait
while cleanup prepares the batch. The gate authorizes each candidate
separately and moves it in that call.
If cleanup refuses a staged move, it restores the original name only
when vacant. When an interrupted move leaves the original entry at the
stage, the report names that location for recovery. Unverified native
results identify the reported destination and exclude the candidate's bytes.

The final gate checks both Trash journals for unresolved intents. It
matches the observed device, inode, entry type and recorded birth time
to the receipt nonce. Renaming the stage or any parent preserves that
hold. Cleanup also holds a selected child inside a recorded stage.
A stage-looking name on a different inode carries no journal authority.
The gate excludes its own exact intent. An earlier unstaged intent can
leave the same original name eligible when its parent identity matches
and its staged sibling is absent.

For standalone moves, the final gate requires the ledger generation and
the durable intent, including the prepared Trash path and expected entry
identity. Each confirmed rename syncs its outcome to the ledger before
the next move. If a process stops after the rename and before the outcome
is saved, the size report verifies the prepared Trash destination and
measures its current allocation once. It checks the recorded entry identity
and the Trash parent identity when available. For entries that can have hard
links, the original and staged names must also be clear of the recorded
identity. An unreadable destination keeps coverage incomplete with its
reason. A replacement at that path contributes no allocation for the
interrupted move. An interruption before the rename leaves the entry at
its source or adjacent stage and adds no Trash allocation.

A confirmed rename still appears in its run report if the ledger is
replaced after the rename.
An independent receipt preserves that result. The size report lists such
receipts under `unledgered_moves` with their original logical `bytes`.
It includes `allocated_bytes` when the destination and its identity can
be verified. A verified allocation contributes to the current subtotal
once, even when an install log also records the move. A departed item
retains its receipt with unknown current allocation. A replaced ledger
keeps coverage incomplete with the reason `ledger replaced during run`.

`trash_coverage.status` describes observation of `recorded_routes` since
`ledger_started_at`, the UTC timestamp of the first dated intent in the
shared Trash ledger. A missing start time, unreadable receipts or
destinations, and unresolved move intents keep coverage incomplete.
`pre_ledger_moves` states that earlier moves without receipts are unknown
and excluded. Earlier receipts that can still be verified contribute to
the measured subtotal.

`trash_coverage.current_usage` describes measurement of the available
receipts. `trash_verified_bytes` gives the measured subtotal even when
coverage is incomplete. `trash_unverified_bytes` and
`trash_unverified_logical_bytes` report historical estimates separately.
Skill-copy maintenance and memory-guard fixture disposal use separate
commands.
Only the owner empties the Trash.
In a preview of either command, the `du` calls run in the background while the folders are
inspected: each group root is sized as its own block plus parallel `du -sk` calls of up to
16 children (a hard link shared by two calls counts twice). An apply sizes the folders
after its moves. The `clean_scratch.py --preview` plans items in 8 parallel processes and
prints them in item order. It also splits each candidate item two levels deep for `du`
(CL-376), so one large held workspace is sized by parallel calls. A folder with more than
64 entries below an item stays one call.

Preview time limit (CL-376, measured 12 November 2026, 10 CPUs, load from other projects).
The 1-minute target of CL-359 was met on the 62.6 GB real scratch and not on 117 GB.
From 100 GB to 180 GB, expect up to 80 seconds at a 1-minute load of 400 to 970:

| Scratch (size report) | Files | Load (1 min) | Preview time, 2 or 3 runs |
| --- | --- | --- | --- |
| Real scratch, 62.6 GB, one 50 GB held workspace | not counted | 850 to 960 | 54.3 s, 56.2 s |
| Synthetic scratch, 117.3 GB, 20 item lines | 0.83 million | 405 to 420 | 73.3 s, 74.0 s, 70.3 s |
| Synthetic scratch, 177.9 GB, 29 item lines | 1.30 million | 730 to 810 | 76.9 s, 72.1 s |

The synthetic scratch holds APFS clones of one 5.4 GB build folder: held, released,
ticket-released, unmarked, legacy, spare and qualification items. The measured cost is
0.40 to 0.63 seconds per GB, or 5.5 to 8.9 seconds per 100,000 files. The time did not
grow with the load in this range. These parts bound it:

- Each file of an item that has no marker hold needs one `lstat` and one plan row.
  All 23 such items (1.06 million files) took 36 s in the 8 processes.
- Each byte outside a build folder and outside Git metadata is hashed (SHA-1) to compare
  it with Git. One 5.4 GB item of such bytes took 27 s in one process.
- The `du` pass took 26 s for 177.9 GB when it ran alone.
- Process inspection (`lsof`, `ps`) took 5 to 10 s.

In October 2026 the preview took 64 to 253 s on several hundred GB at load 147 to 172.
To stay below 1 minute, keep the scratch below the 50 GB budget: run `--release-done` and
apply cleanup at each round boundary.

Preview is read-only and apply computes new decisions, inventories and process
observations. Preview caches one process snapshot for the pass; build apply
refreshes it once before the batch, then rechecks inventories and installation
identity under the build lease. Scratch cleanup matches open files and current
directories by device and inode against the candidate entries. The staged
check applies the same protection after rename. Process path text also
supplies a match. An escaped name with missing identity keeps any candidate
it could refer to. Process paths are deduplicated before resolution. Each
distinct `ps` command line is parsed once.
Evidence apply takes one initial process snapshot for eligible items and one
fresh snapshot before its Trash batch, rechecking only selected trees, markers
and current ticket statuses. Retained containers and policy refusals need no
process observation. Each top-level evidence tree is inventoried once for
inspection; container sizes are summed bottom-up. Hand-in discovery stops at
store roots (directories containing `checklist.sqlite` or `database.sqlite`),
`managed`, `source-captures`, `source`, `src` and `.build` trees, and unscoped
containers with no ticket hand-ins. Those containers stay and report their full
logical size and retention reason; their contents are never independent cleanup
candidates. Scoped hand-ins still inspect every descendant for ownership and
protection, and selected trees are inventoried again before moving.
Live data, installed/rollback apps, in-use paths, links outside the SwiftPM
exception above and unknown ownership are retained. Process inspection failure
refuses retirement. Every item reports its path, logical byte count and reason; successful moves report a
Trash destination and a total `bytes_removed`. These are bytes moved out of the
working folders, not recovered disk space; Trash retains them. Other tools must
honor the build/slot leases; external noncooperating writers can still race a
filesystem inspection, so do not run cleanup during unrelated manual writes.

Slot lifecycle and bounded-check cleanup are described in
[test instances](test-instances.md#cleanup-after-bounded-checks). This command is
separate from `clean_scratch.py`, which handles session scratch and qualification
caches and never retires hand-in evidence.
