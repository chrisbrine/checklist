# Checklist desktop

The standalone `checklist-desktop` binary hosts the packaged web client and its Wasm core. Tao owns the workspace windows and floating capture panel. Wry uses WKWebView on macOS, WebView2 on Windows and WebKitGTK on Linux. No web server, Node runtime or second set of UI pages is required.

## Build and launch

Use Rust 1.96 or newer. Linux also needs GTK 3, WebKitGTK 4.1, D-Bus and their development files. Use a native Windows MSVC toolchain and the WebView2 runtime on Windows. On macOS use the Xcode command line tools.

Run these commands in `apps/desktop` with `WEBAPP` pointing to the output of the shared web build and `PIN` set to the release SHA-256 of the raw asset manifest.

```sh
cargo build --locked
cargo test --locked
cargo clippy --all-targets --locked --no-deps -- -D warnings
target/debug/checklist-desktop --bundle "$WEBAPP" --bundle-sha256 "$PIN" --server "$ORIGIN" --fingerprint
```

The launcher must provide the manifest digest from a trusted release. The shell refuses an absent or mismatched pin before opening any profile. The shell rejects noncanonical names, extra files, symlinks, wrong types, lengths and hashes. It serves only the verified memory snapshot. The native host holds back main.js until the packaged adapter confirms protocol v1 is ready.

## First connection and recovery

Use the canonical HTTPS origin without a trailing slash. Check the displayed device fingerprint and server ID through the owner's trusted enrollment flow. To complete an approved pairing, supply `--approval-id` and `--confirm-server` with the issued approval UUID and independently confirmed server UUID. Pipe the one-time code on standard input from a private source. The app refuses interactive input and never needs the code in command arguments. Subsequent launches need only the bundle and its pin.

The host keeps a single profile per OS user. It rejects an origin change and checks the installation identity before renewing credentials. macOS uses a non-exportable P-256 signing handle in the Secure Enclave, refusing pairing when the enclave is unavailable or an existing key has a different backend. Existing Swift sign-in state is left alone. Windows uses a non-exportable CNG key and protects the local cipher key, device fingerprint and refresh credentials with user-only DACLs and current-user DPAPI. Linux selects Secret Service when available, otherwise a private file. An existing keyring profile fails closed if its keyring disappears.

Settings live under the system configuration directory in `Checklist` on macOS and Windows or `checklist` on Linux. Windows device credentials live under local app data. Unix directories must be mode 0700 and files 0600. Treat the whole profile and backups as sensitive. The local encryption key is protected by the credential store.

- Pass `--stream testing` or `--stream nightly` to select an update stream. You can also change it in Settings → Appearance and updates.
- Shared forms save drafts by scope, request, revision and field. A confirmed send clears only the matching text. The protocol limits a place message, including draft metadata, to 16 KiB.
- Before sending a durable command the host journals the exact intent and server admission under the page command ID. Use `--pending` to list unconfirmed IDs and methods. Use `--retry ID` to retry an exact pending intent after restarting. No automatic replay runs at launch. Credential staging and app-flow starts bypass the journal.
- The encrypted journal holds up to 8,192 rows or 64 MiB. Compaction preserves pending intents and removes settled receipts. Separate encrypted sets retain compacted UUIDs to prevent fresh admissions on replay. These sets grow with the number of compacted commands. Reconcile a compacted result against server state.
- The v1 file picker returns opaque handles. A single-file picker titled `Save As` opens the system save dialog. Reveal opens the selected item's containing folder. Handles expire with the view. A save selection alone writes no file.

## Workspace windows and capture

Choose **New Window** in Settings or use Option-Command-N on Mac and Ctrl-Shift-N on Linux and Windows. Each window has a separate view ID, bridge, navigation and transfer handles. They share one owner session, journal and updater. Closing a workspace saves the last route in the encrypted profile. **Reopen Last Workspace** reads that route again after a restart. The page checks project access before restoring a tab.

Use **Quick Capture** in Settings, the tray or the menu bar. The default global shortcut is Control-Option-Command-N on the signed Mac app and Ctrl-Alt-N on Windows and Linux. The panel can open after closing the last workspace while a tray or shortcut remains active. Global shortcuts depend on the desktop session and may be unavailable under some Wayland compositors. The panel saves text locally. Long saves use ordered messages with a single final write. Closing or quitting waits for saves. File selections require confirmation before discarding.

**Desktop settings** controls the shortcut, status icon, global and per-project notifications, and text size. Use Command or Ctrl with +, − or 0 to adjust or reset text. Linux reports notification service capabilities because the desktop controls permission. Windows queries its toast setting. The signed Mac app reports notification authorization. **Save Diagnostics** creates a new JSON file containing platform, architecture, version, alert settings, muted project count, shortcut availability preference and text size. It omits paths, identifiers, credentials, keys, command bodies and draft text. **Show App Data Folder** opens the system file manager.

After project creation or from **Project settings → Workspace**, select an existing enrolled folder. The host compares the selected directory handle to the machine grant and root fingerprint in a fresh project settings read. The web page receives the verified label only. Creating a project and binding or replacing a machine grant remain separate operations.

### Signed Mac app

The Mac app checks its existing OwnerPrivate installation pin before connecting. An unpaired installation prepares a Secure Enclave signing key and asks for approval in a native panel. Confirm the server and device fingerprint independently. The device binding is stored using the existing private store after the service validates the pairing. Losing the refresh credential triggers a new owner challenge against that binding.

On startup, retry a failed connection after unlocking or reconnecting. If the hardware key is lost or revoked, choose **Pair again** and obtain a new owner approval. The old profile remains separate. Do not resend unconfirmed actions from a new identity without reconciling them first.

The initial import reads the scoped Swift journal through PrivateFileStore. It checks pending command IDs, admission data, route and project consistency, and drafts before writing encrypted desktop records. The import marker is written last. The source stays unchanged. A malformed entry or conflict stops import. Simple unsent capture text can reopen in the floating panel. The archive retains the original bytes for feature-specific recovery. Import never submits a command. The standalone recovery flags do not apply to the signed Mac bundle.

## Desktop releases and recovery

**Check for updates** shows the installed version, selected stream and any newer compatible release. **Update & restart** rechecks the selected release, downloads it in the background and restarts after a second check for unfinished work. Finish sending or clear edits first. Starting a new edit during a download cancels the automatic restart. Close other Checklist windows before applying a release so one page cannot discard another page’s edits. The idle option is off by default. When enabled, it waits for five minutes of inactivity with no open dialogs, unfinished writes, unsaved fields or pending draft storage. The browser keeps its existing click-to-reload behavior.

### Provisioning

Install the release binary under its published name in a user-writable installation directory. Linux and Windows start with the trusted web package and pin supplied by the launcher. On macOS use the signed universal `Checklist.app` built with `mac-bundle`. The signed app has its own `org.checklist.app` profile subdirectory. The standalone development binary on macOS cannot replace an app bundle.

Provision two private files inside the desktop profile’s `updates` directory through a separately authenticated installation process. Use the profile permissions described above.

- `release-keys.json` contains the canonical release pin set defined by the [publisher](../../docs/release-pipelines.md). Map each trusted key ID to the lowercase hex of its 32-byte Ed25519 public key. Sort keys, omit whitespace and end with one LF. Never take pins from the release feed or test vectors.
- `policy.json` binds the paired origin to the last independently verified server migration. For example, `{"origin":"https://example.org","server_schema":"070269"}` starts an unversioned bootstrap build with empty sequence history. For an existing published installation include an `installed` object with its `stream`, `version`, numeric `sequence` and `digest` (lowercase SHA-256 of the signed channel JSON including LF). Provision this before first use. Update the six-digit migration after qualifying a server upgrade. The service discovery response alone does not establish that migration.
- Private providers can receive read-only authentication through the process environment variables `CHECKLIST_UPDATE_GITEA_TOKEN` and `CHECKLIST_UPDATE_GITHUB_TOKEN`. Use the platform secret broker. Credentials stay off redirects and out of the web view.

With both files provisioned the host checks after startup and every four hours. It tries Gitea Releases first, then GitHub Releases independently. Missing trust or compatibility information prevents installation. Each provider must supply canonical signed v1 metadata, the matching versioned checksum list and exact archive lengths and hashes. The recorded version and sequence must advance within the chosen stream. Changing streams preserves both histories.

### Restart and rollback

The helper waits for the old app’s profile lock. Windows and Linux keep a hard-linked previous executable and atomically rename the staged one on the same filesystem. Their paired web assets come from the same signed release. The Mac checks Developer ID, team, app and CLI identifiers, signatures on both architectures and absence of installation permits before exchanging whole app directories. Only its own retired transaction is eligible for Trash after checking for open files and unexpected changes.

The helper commits the new version only after the trial opens the authenticated workspace and acknowledges that transaction within 60 seconds. A failed or interrupted trial restores the previous installation and web pin. The same failed release requires manual retry. The updater never replays the action journal or replaces draft, owner or credential storage. Keep the private update ledger and retained transaction directories intact for recovery. An interrupted download is retired at the next launch.

The standalone test suite includes loopback signed releases. On macOS, set `CHECKLIST_TEST_SIGNED_APP` to a disposable signed universal staging bundle with the reviewed web resources and run `cargo test --locked updater::rehearsal::mac_test::signed_app_update_launch_and_rollback -- --ignored --exact`. The rehearsal operates on copies and uses isolated smoke profiles.

## Isolated native smoke test

Use a private disposable temporary directory. On Linux run the following command under Xvfb. On macOS and Windows omit the Xvfb prefix.

```sh
xvfb-run -a target/debug/checklist-desktop --smoke-test \
  --bundle "$WEBAPP" --bundle-sha256 "$PIN" --smoke-output "$TMPDIR/report.json"
```

`--headless-check` is an alias for `--smoke-test` and still requires a native WebView. The process starts a loopback HTTPS fixture on a free port. An optional `--server https://127.0.0.1:PORT` selects its bind port. The fixture trusts no installed owner credentials. Its generated certificate is scoped to this run. The test uses isolated storage on Windows and Linux and an in-memory Mac signing identity to avoid writing a test entry to the login Keychain.

The report requires the real adapter handshake, a rendered mock project, Connected on a quiet stream before the first change, an SSE change replayed after reconnect, a P-256 signature checked against the paired public key and request digest, and a matching owner receipt in page JavaScript. Choose a new output path for each run. The command prints JSON on standard output as well. Retire the disposable temporary directory after the process exits.

This check covers the shell and shared startup path. It does not qualify production enrollment, persistent login Keychain or Secret Service access, every owner form, or the release updater.

## Shared form and upload integration test

Use an isolated, disposable PostgreSQL 19 cluster on IPv4 loopback with permission to create databases. Keep the cluster and a fresh `TMPDIR` inside the test workspace. Never point the test at a persistent cluster. Run from the repository root with Python 3.11+, cached server dependencies and the server Rust toolchain.

```sh
export CHECKLIST_TEST_DATABASE_URL="postgresql://postgres@127.0.0.1:59836/postgres?sslmode=disable"
python3 apps/desktop/fixtures/service/build.py
server/target/debug/desktop-service-test > "$TMPDIR/fixture.pem"
```

The driver creates a fresh database, runs the real Checklist server registry, owner ingress and transfer edge, and substitutes the repository's S3 test double for storage. It publishes its test certificate on stdout and accepts one fresh device on HTTPS loopback port 59837. Once the certificate is ready, run the native smoke command above with `--fixture-ca "$TMPDIR/fixture.pem"` and a new report path. For a remote WebView, forward only that loopback port and copy only the public test certificate.

This mode submits the shared New ticket form, waits for the Wasm device-receipt check and reads the unique title back from the server. It also reserves an attachment, encounters a deliberate first PUT failure, reissues the transfer and checks the published digest after commit. The fixture publishes a Needs You request through PostgreSQL, breaks the live stream, and publishes a second request only after a cursor-bearing reconnect. The probe checks the open inbox and badge after both changes, decodes answer, snooze, cancellation and message receipts through Wasm on first send and replay, and reads back an answer and a whitespace-padded ticket note. The Notes dialog must warn on an oversized draft, recover after a smaller edit and clear the confirmed text. The separate mock check also exercises SSE delivery. Both modes open a second workspace, select Epics, close and reopen it, check preferences, then restore a long Unicode capture after both workspaces close. Stop the driver and start a fresh one per platform. After testing, close forwards, stop PostgreSQL and retire the whole test workspace to Trash.


For an unstaged desktop qualification run `apps/macos/scripts/deploy_mac.sh WORKTREE --check-only` from the repository root. This includes new Rust and JavaScript modules and the worktree WebApp pin. The shared server crates still come from the base commit. Set `CHECKLIST_KEEP_WEB_PACKAGES=1` for each web build that must preserve existing packages. With the loopback fixture CA supplied, the staged app verifies a separate temporary Secure Enclave binding, refresh, owner reauthentication, journal import and workspace writes. The signed updater rehearsal uses a disposable copy of that stage.
