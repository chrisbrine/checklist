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

A production launcher should supply the digest from a trusted release. Without a pin, the shell still verifies every file against the manifest, but a replacement of the manifest and all files together could pass. The shell rejects noncanonical names, extra files, symlinks, wrong types, lengths and hashes. It serves only the verified memory snapshot. The native host holds back main.js until the packaged adapter confirms protocol v1 is ready.

## First connection and recovery

Use the canonical HTTPS origin without a trailing slash. Check the displayed device fingerprint and server ID through the owner's trusted enrollment flow. To complete an approved pairing, supply `--approval-id` and `--confirm-server` with the issued approval UUID and independently confirmed server UUID. Pipe the one-time code on standard input from a private source. The app refuses interactive input and never needs the code in command arguments. Subsequent launches need only the bundle and its pin.

The host keeps a single profile per OS user. It rejects an origin change and checks the installation identity before renewing credentials. The Mac uses a separate Keychain service, `org.checklist.desktop.v1`, for an exportable software P-256 key and credentials. Existing Swift sign-in state is left alone. Windows uses user-only DACLs and current-user DPAPI through the shared Windows session library. Linux selects Secret Service when available, otherwise a private file. An existing keyring profile fails closed if its keyring disappears.

Settings live under the system configuration directory in `Checklist` on macOS and Windows or `checklist` on Linux. Windows device credentials live under local app data. Unix directories must be mode 0700 and files 0600. Treat the whole profile and backups as sensitive. The local encryption key accompanies the device key.

- Pass `--stream testing` or `--stream nightly` to select an update stream. Status and stream selection are available. Check and Apply report that no provider is configured until the updater is integrated.
- The page saves identifiable, non-secret text areas on trusted input and restores them on focus. The protocol limits a place message, including draft metadata, to 16 KiB.
- Before sending a command the host journals the exact intent and server admission under the page command ID. Use `--pending` to list unconfirmed IDs and methods. Use `--retry ID` to retry an exact pending intent after restarting. No automatic replay runs at launch. Completed receipts are cached for same-ID retries.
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
