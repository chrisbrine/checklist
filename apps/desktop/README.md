# Checklist desktop

The standalone `checklist-desktop` binary hosts the packaged web client and its Wasm core. Tao owns the window. Wry uses WKWebView on macOS, WebView2 on Windows and WebKitGTK on Linux. No web server, Node runtime or second set of UI pages is required.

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

- Pass `--stream testing` or `--stream nightly` to select an update stream. Status and stream selection are available. Check and Apply report that no provider is configured until the updater is integrated.
- Shared forms save drafts by scope, request, revision and field. A confirmed send clears only the matching text. The protocol limits a place message, including draft metadata, to 16 KiB.
- Before sending a durable command the host journals the exact intent and server admission under the page command ID. Use `--pending` to list unconfirmed IDs and methods. Use `--retry ID` to retry an exact pending intent after restarting. No automatic replay runs at launch. Credential staging and app-flow starts bypass the journal.
- The encrypted journal holds up to 8,192 rows or 64 MiB. Compaction preserves pending intents and removes settled receipts. Separate encrypted sets retain compacted UUIDs to prevent fresh admissions on replay. These sets grow with the number of compacted commands. Reconcile a compacted result against server state.
- The v1 file picker returns opaque handles. A single-file picker titled `Save As` opens the system save dialog. Reveal opens the selected item's containing folder. Handles expire with the view. A save selection alone writes no file.

## Isolated native smoke test

Use a private disposable temporary directory. On Linux run the following command under Xvfb. On macOS and Windows omit the Xvfb prefix.

```sh
xvfb-run -a target/debug/checklist-desktop --smoke-test \
  --bundle "$WEBAPP" --bundle-sha256 "$PIN" --smoke-output "$TMPDIR/report.json"
```

`--headless-check` is an alias for `--smoke-test` and still requires a native WebView. The process starts a loopback HTTPS fixture on a free port. An optional `--server https://127.0.0.1:PORT` selects its bind port. The fixture trusts no installed owner credentials. Its generated certificate is scoped to this run. The test uses isolated storage on Windows and Linux and an in-memory Mac signing identity to avoid writing a test entry to the login Keychain.

The report requires the real adapter handshake, a rendered mock project, an SSE change delivered into the page, a P-256 signature checked against the paired public key and request digest, and a matching owner receipt in page JavaScript. Choose a new output path for each run. The command prints JSON on standard output as well. Retire the disposable temporary directory after the process exits.

This check covers the shell and shared startup path. It does not qualify production enrollment, persistent login Keychain or Secret Service access, every owner form, or the release updater.

## Shared form and upload integration test

Use an isolated, disposable PostgreSQL 19 cluster on IPv4 loopback with permission to create databases. Keep the cluster and a fresh `TMPDIR` inside the test workspace. Never point the test at a persistent cluster. Run from the repository root with Python 3.11+, cached server dependencies and the server Rust toolchain.

```sh
export CHECKLIST_TEST_DATABASE_URL="postgresql://postgres@127.0.0.1:59836/postgres?sslmode=disable"
python3 apps/desktop/fixtures/service/build.py
server/target/debug/desktop-service-test > "$TMPDIR/fixture.pem"
```

The driver creates a fresh database, runs the real Checklist server registry, owner ingress and transfer edge, and substitutes the repository's S3 test double for storage. It publishes its test certificate on stdout and accepts one fresh device on HTTPS loopback port 59837. Once the certificate is ready, run the native smoke command above with `--fixture-ca "$TMPDIR/fixture.pem"` and a new report path. For a remote WebView, forward only that loopback port and copy only the public test certificate.

This mode submits the shared New ticket form, waits for the Wasm device-receipt check and reads the unique title back from the server. It also reserves an attachment, encounters a deliberate first PUT failure, reissues the transfer and checks the published digest after commit. The fixture publishes a Needs You request through PostgreSQL, breaks the live stream, and publishes a second request only after a cursor-bearing reconnect. The probe checks the open inbox and badge after both changes, decodes answer, snooze, cancellation and message receipts through Wasm on first send and replay, and reads back an answer and a whitespace-padded ticket note. The Notes dialog must warn on an oversized draft, recover after a smaller edit and clear the confirmed text. The separate mock check also exercises SSE delivery. Stop the driver and start a fresh one per platform. After testing, close forwards, stop PostgreSQL and retire the whole test workspace to Trash.
