# Checklist macOS App Build and Install Flow

Agents on Nalgrove build, test, sign, and install `/Applications/Checklist.app` on `adama` without keeping a Git checkout on the Mac.

## Command

```bash
apps/macos/scripts/deploy_mac.sh <commit> [--check-only] [--permits <plist>]
```

- `<commit>`: any Git commit in this repository (resolved to its full 40-char SHA).
- `--check-only`: syncs the commit and runs unsigned build/tests on `adama` without signing or installing.
- `--permits <plist>`: embeds reviewed public machine approval permits in the production bundle's `Info.plist` for one-time `--approve-container-machine` approval.

## Warm Workspace and Steps

1. **Exact archive and content-based sync**: Exports `apps/macos`, `script/retire_old_bundles.py`, and `script/publication_lock.py` at `<commit>` and syncs them with `rsync -rlc --delete` into the fixed warm folder `~/Library/Caches/ChecklistBuild/repo` on `adama`, preserving `apps/macos/.build/`, `.local/`, and unchanged file timestamps so SwiftPM stays warm.
2. **Unsigned checks (`ssh adama`)**: Runs `swift build -Xswiftc -warnings-as-errors`, `swift test -Xswiftc -warnings-as-errors`, and `(cd apps/macos/scripts && python3 -m unittest test_stage.py test_owner_confirmation.py)`.
3. **Signed production stage (`/shared/bin/mac-signed`)**: Runs `apps/macos/scripts/mac_stage_and_install.sh` inside the temporary vault signing keychain (`FLEET_SIGNING_KEYCHAIN`):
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
