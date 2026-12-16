# Checklist macOS App Build and Install Flow

Agents on Nalgrove build, test, sign, and install `/Applications/Checklist.app` on `adama` without keeping a Git checkout on the Mac.

## Command

```bash
apps/macos/scripts/deploy_mac.sh <commit> [--check-only] [--cli] [--permits <plist>]
```

- `<commit>`: any Git commit in this repository (resolved to its full 40-char SHA).
- `--check-only`: syncs the commit and runs unsigned build/tests on `adama` without signing or installing.
- `--cli`: after the Swift checks, also builds the unsigned aarch64 `checklist` CLI at `<commit>` with `apps/macos/scripts/build_mac_cli.sh` (CL-699). It updates the fixed warm Rust lane `~/Library/Caches/ChecklistBuild/repo/.local/cli/server` in place, keeps its `target/`, and moves removed or replaced source files to the run's input folder, which goes to the Mac Trash. Then it runs `cargo fetch --locked --target aarch64-apple-darwin` and the offline release build with `MACOSX_DEPLOYMENT_TARGET=14.0` and `CARGO_PROFILE_RELEASE_STRIP=none` ([build matrix](server/decisions.md#build-matrix)), and prints the CLI's version and SHA-256. It signs and installs no CLI: the production stage still bundles the installed `/Library/ChecklistMachine/checklist`.
- `--permits <plist>`: embeds reviewed public machine approval permits in the production bundle's `Info.plist` for one-time `--approve-container-machine` approval.

## Warm Workspace and Steps

1. **Exact archive and content-based sync**: Exports the app, icon, staging helpers and owner-confirmation verifier at `<commit>`. The launcher reports the Mac driver's hash and uses the archived driver for commits that include it. A Mac-side lease serializes source sync and checks. The content-based sync uses `rsync -rlc --delete` in the fixed warm folder `~/Library/Caches/ChecklistBuild/repo` on `adama`, preserving `apps/macos/.build/`, `.local/`, and unchanged file timestamps.
2. **Unsigned checks (`ssh adama`)**: The first check and every release run the full Swift test suite. On later `--check-only` runs, the SwiftPM target graph selects dependent test targets from changed sources and test fixtures. A verified receipt for the same input and debug binary hashes can skip a repeat check. Manifest changes, unknown ownership and custom test inputs run the full suite. If SwiftPM tests leave the debug executable unchanged or absent, the check builds `--product ChecklistApp` explicitly. Python checks cover staging, owner confirmations and affected-target selection. Sync, debug product lookup, tests and any explicit product build report separate durations.
3. **Signed production stage (`/shared/bin/mac-signed`)**: The launcher serializes signed Checklist deploys. The Mac driver reacquires its source lease and verifies the warm source still matches the checked archive before staging. `apps/macos/scripts/mac_stage_and_install.sh` runs inside the temporary vault signing keychain (`FLEET_SIGNING_KEYCHAIN`).
   - Resolves the `Developer ID Application` identity for team `M97PTQ2G59` without printing identity fingerprints or secrets.
   - Calls `apps/macos/scripts/stage.py --production --configuration release --cli /Library/ChecklistMachine/checklist`, which builds universal `arm64` + `x86_64`, rejects any Keychain API import (`nm -u`), enables Hardened Runtime, verifies zero unexpected entitlements, and runs `codesign --verify --deep --strict`.
4. **Atomic install and rollback**:
   - Verifies any existing `/Applications/Checklist.app` is `org.checklist.app` signed by team `M97PTQ2G59`.
   - Stages via `ditto` into `/Applications/.Checklist-incoming-<UTC>-<pid>.app`, re-verifies strict codesign and zero Keychain imports, quits a running `ChecklistApp`, moves the previous app to `/Applications/.Checklist-previous-<UTC>-<pid>.app`, and moves the incoming bundle to `/Applications/Checklist.app` (restoring the previous bundle automatically on failure).
   - Writes `~/Library/Caches/ChecklistBuild/repo/.local/build/last-install.json`.
   - Runs `script/retire_old_bundles.py --after-install --keep <previous>` to move older unused `.Checklist-*.app` bundles to `~/.Trash` while keeping the immediate previous bundle for rollback.

## Retiring the Previous Rollback Bundle

After installed checks pass on `adama`, retire the immediate previous bundle to the Mac Trash:

```bash
ssh adama 'python3 "$HOME/Library/Caches/ChecklistBuild/repo/script/retire_old_bundles.py" --retire-previous'
```
