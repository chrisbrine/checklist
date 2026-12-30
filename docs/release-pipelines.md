# Checklist releases

The owner selected two streams on 29 December 2026. Reviewed `main` builds go
to **nightly**. **Testing** promotes one independently qualified nightly
without rebuilding. There is no stable release flow while the project has
so few contributors. No other stream is valid, including `stable`.

[Release workflow](../.gitea/workflows/release.yml) ·
[Wire implementation](../scripts/release/manifest.py) ·
[Shared Rust verification vectors](../scripts/release/test_vectors.json)

## Trust and wire format

Get pins from the installed client or a separately authenticated configuration.
Never bootstrap them from a downloaded feed, a release body, or the test vectors.
A pin file is one canonical JSON object mapping key IDs to lowercase hex of
the raw 32-byte Ed25519 public keys. Use separate pin sets for release,
Mac attestation and qualification. The release public key is the only one
an updater needs.

For stream S, fetch `channel-S.json` and `channel-S.json.sig` from the
`channel-S` release. Require canonical UTF-8 JSON, exactly one final LF, object
keys sorted recursively, no whitespace between tokens, no BOM, no duplicate
keys, no extra fields, no nulls or floats. Each metadata file is at most
65,536 bytes. All v1 strings use ASCII. Integers are positive and at most
9,223,372,036,854,775,807. The byte encoding equals Python
`json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)`
plus LF. A verifier must check the original bytes for canonical form.

The detached signature object has exactly `key_id`, `fingerprint` and
`signature`. Require an exact match between the key ID and the manifest's
`signing_key_id`, look it up in the trusted set, and compare the lowercase
hex SHA-256 fingerprint of the raw public key. Verify the 64-byte lowercase
hex-encoded Ed25519 signature over the **entire original JSON including LF**.
Use ordinary Ed25519 without prehashing. In the vectors, decode the outer JSON
once and use UTF-8 bytes of each `payload` and `detached` string, the provided
`pins` and reference instant `at`. Both vectors contain synthetic inventories.

| Required v1 field | Validation |
| --- | --- |
| `schema_version` | Integer 1 |
| `stream` | Exact locally requested `nightly` or `testing` |
| `sequence` | Strictly greater than the installed high-water mark for this stream. Zero is the initial local floor only. |
| `version` | `MAJOR.MINOR.PATCH-S.YYYYMMDD.sequence`, e.g. `0.1.0-nightly.20261229.1`. Base components are 1–9 decimal digits without redundant leading zeros. Use publication date and sequence. Compare numerically within a stream. |
| `commit_sha` | 40 lowercase hex digits, preserved on promotion |
| `published_at`, `expires_at` | RFC 3339 UTC with whole seconds and Z. Require publication ≤ trusted clock < expiry ≤ publication + 30 days. |
| `min_server_schema_migration` | Six ASCII digits, e.g. `070269`. Check server compatibility before installing a client. A server upgrade must qualify required migrations before switching. |
| `signing_key_id` | 1–64 ASCII letters, digits, dot, underscore or hyphen, first character alphanumeric |
| `providers` | Ordered array of two objects containing only `id` and `base_url`, exactly as below |
| `artifacts` | Closed map keyed by component, then target, then an object with exactly `filename`, `size_bytes` and `sha256` |

| id | base_url |
| --- | --- |
| gitea | `https://git.nalgrove.home.arpa/chris/checklist/releases/download` |
| github | `https://github.com/chrisbrine/checklist/releases/download` |

Read `{base_url}/{tag}/{filename}`. For private repos use authenticated
provider downloads. Never forward credentials to redirected hosts. Prefer
Gitea, then try GitHub independently with the same stream, pins and floor.
After verifying a rolling manifest prefer the immutable tag
`{stream}-{version}` for assets. Reject a mixed, partially updated or invalid
set. Compare size in bytes and lowercase SHA-256 of every archive with its
signed record. `SHA256SUMS` is the byte-sorted concatenation of
`<digest>  <filename>\n` (two ASCII spaces). It must match the signed records.
Persist the stream's sequence atomically after successful installation. Never
accept a repeated sequence, including when changing providers.

## Build inputs and reproducibility

Run from repository root. [stage.py](../scripts/release/stage.py) builds
locked binaries in the existing warm target. Use fresh staging directories
outside the checkout. Stage the same reviewed commit on each host. The build
resolves each binary's owning package from offline Cargo metadata for that
checkout. For example, the transfer edge can live in `checklist-objects`.
The standalone relay builds from `apps/relay`.
The packager expects `STAGE/component/target/` with these contents.

| Component | Target | Contents |
| --- | --- | --- |
| server-bundle | linux-amd64 | `checklist-server`, `checklist-web-gateway`, `checklist-transfer-edge`, `checklist-integration-edge`. Packaging adds the complete `web-bundle/` tree. |
| web-bundle | any | Output directory from `./apps/web/build.sh --target web` including Wasm. Archive the validated `asset-manifest.json` as `manifest.json`. Restore its original name when using the existing web inventory checker. |
| cli, relay | linux-amd64-musl, darwin-universal, windows-amd64 | `checklist` and `checklist-relay` respectively, with `.exe` on Windows |
| desktop | linux-amd64, windows-amd64, darwin-universal | `checklist-desktop`, `checklist-desktop.exe`, signed `Checklist.app` with both `Contents/MacOS/ChecklistApp` and `Contents/MacOS/checklist` |

All eleven archives are mandatory. Names are `component-target.tar.gz` except
Windows `component-target.zip`. Entries are sorted regular files with no
symlinks. Tar uses uid, gid and time zero, gzip mtime zero and no source
filename. ZIP uses 1 January 1980. Programs get 0755, data 0644. Fix the
Python and compression versions for byte-for-byte reproduction from identical
inputs. Signing an app again can change its bytes. The packager checks ELF
headers and absence of a dynamic interpreter on the static targets, AMD64
PE32+, both Mach-O architectures and the web inventory. Native qualification
must still test startup, static linkage and signing.

1. Build the Windows staging tree with
   `python3 scripts/release/stage.py --staging-dir "$STAGE"`.
2. Prepare a distribution app without installation permits. The signed
   `Info.plist` must name `ChecklistApp` as `CFBundleExecutable`. Approval,
   revocation, host, computer rename and grant permit keys are forbidden
   even when empty. Rebuild a clean distribution app if any are present.
   Never edit the signed plist. Sign both universal programs and the app
   through the approved `/shared/bin/mac-signed` route.
   On the Mac run the same staging command with `--signed-app "$APP"`.
   With the Mac attestation key supplied privately, run the following on
   that host. It checks the Apple signature before and after a tar round trip,
   checks both executable modes on extraction and binds the complete Mac
   file inventory to the reviewed commit.
   ```sh
   python3 scripts/release/receipts.py --signing-key-id "$MAC_KEY_ID" \
     --output "$STAGE/mac.json" mac --staging-dir "$STAGE" --commit-sha "$SHA"
   ```
3. Merge both trusted native outputs, including `mac.json` and `mac.json.sig`,
   into a read-only `$CHECKLIST_RELEASE_HOME/native/$SHA/` on the publisher.
   Keep Windows uploads restricted to the trusted native builder. For a manual
   build, merge into a private stage and run the Windows command from step 1
   on Linux as well. Linux builds the server, web app, static tools and desktop.

## Runner and automation

Provision a dedicated, protected Linux runner labelled `checklist-release`
for this repository before enabling the workflow. Restrict its identity,
vault access and dispatch to reviewed main. Give it an isolated clean source
tree, persistent warm Cargo target, pinned checkout action, Linux desktop
build dependencies, musl and Wasm toolchains, Fleet task wrapper, Infisical
CLI and the internal CA. The workflow assumes the unified desktop Cargo
project at `apps/desktop`, its signed Mac output and commit-specific native
inputs. A missing component fails the job. This workflow does not enroll
runners, install clients or enable schedules on the host.

Use Python 3.11+ with `cryptography`, or Linux with OpenSSL 3, memfd and
procfs. No pip access is needed. Set `CHECKLIST_RELEASE_HOME` to a protected
persistent directory on the same filesystem as Fleet task scratch. Install
`release-keys.json`, `mac-keys.json`, `qualification-keys.json` and a one-line
`active-key-id` there. Keep all publishers on the same lock and sequence
state. The job builds nightly at 2:15 AM MST (Vancouver) or on manual
dispatch. For testing, select `testing` and supply the exact versioned
`nightly_tag`. It fetches the original Gitea assets, checks the signed
qualification receipt, increments the independent testing counter and
re-signs without compiling. The commit, migration floor and all artifact
bytes remain unchanged.

The runner reads `CHECKLIST_RELEASE_SIGNING_KEY_B64`, `GITEA_TOKEN` and
`GITHUB_RELEASE_TOKEN` with `secrets get NAME`. The standalone publisher
also accepts `GITHUB_TOKEN` for the mirror. Grant release access for these
two repositories only. Create each Ed25519 key inside a secure provisioning
session with `openssl genpkey -algorithm ED25519`, piping stdout directly
through base64 to the approved Infisical secret input. Store the standard
base64 of the whole unencrypted PKCS#8 PEM. Never display the output, use
shell tracing, or put key material in the checkout. The standalone signer
also supports `--signing-key-file` pointing to an existing protected PEM.
Use separate vault identities for Mac and qualification receipts, both using
`CHECKLIST_ATTESTATION_KEY_B64` in their own process. Export only the raw
public key for pinning. To rotate, distribute the new ID and public key
alongside the old one through a trusted update first. Confirm coverage,
switch the signer, then remove retired pins. Revoke compromised keys via
trusted configuration immediately. Never reuse an ID for another key.

## Run manually

Use the current per-stream sequence from verified release history. Use 0
only for a new stream. Each output directory must be new. Supply keys
through the vault-backed environment described above.

```sh
R=scripts/release
python3 "$R/package.py" --staging-dir "$STAGE" --output "$OUT" \
  --base-version "$(cat VERSION)" --migration "$MIGRATION" --commit-sha "$SHA" \
  --pins "$PINS" --mac-pins "$MAC_PINS" --signing-key-id "$KEY_ID" \
  --current-sequence "$NIGHTLY_FLOOR"
python3 "$R/manifest.py" --directory "$OUT" --pins "$PINS" \
  --stream nightly --current-sequence "$NIGHTLY_FLOOR"
python3 "$R/publish.py" --directory "$OUT" --pins "$PINS" \
  --stream nightly --current-sequence "$NIGHTLY_FLOOR" --dry-run
```

After independent qualification of that exact nightly, the qualification
operator signs the receipt. Place the resulting pair at
`$CHECKLIST_RELEASE_HOME/qualified/$NIGHTLY_TAG.json` and its `.sig` sibling.
Its signed fields are `kind=nightly-qualified-v1`, `signing_key_id`,
`commit_sha` and `manifest_sha256` over the canonical nightly with LF.

```sh
python3 "$R/receipts.py" --signing-key-id "$QA_KEY_ID" --output "$RECEIPT" \
  qualified --directory "$OUT" --pins "$PINS"
python3 "$R/promote.py" --directory "$OUT" --nightly-tag "$NIGHTLY_TAG" \
  --receipt "$RECEIPT" --qualification-pins "$QA_PINS" --output "$TESTING" \
  --pins "$PINS" --signing-key-id "$KEY_ID" --current-sequence "$TESTING_FLOOR" \
  --current-source-sequence "$LAST_PROMOTED_NIGHTLY"
python3 "$R/publish.py" --directory "$TESTING" --pins "$PINS" \
  --stream testing --current-sequence "$TESTING_FLOOR" --dry-run
```

Omit `--dry-run` only for authorized publication. The publisher verifies
offline first and uses HTTPS Releases APIs only. It sends each versioned
prerelease and rolling replica to Gitea first, then GitHub. Gitea uses
multipart attachment uploads. GitHub uses raw bytes on its uploads host.
The ordinary Git mirror remains responsible for commit replication.
The publisher performs no Git pushes.

## Retry, recovery and rollback

The release body records sequence, version and manifest digest for upload
reconciliation. Testing also records `source_sequence`, the last promoted
nightly number. Supply that number as `LAST_PROMOTED_NIGHTLY` for manual
promotion, using 0 only before the first promotion. The workflow reads
the floor from the primary. Keep the signed `promotion.json` and
`promotion.json.sig` with the local testing output. They bind that source
number to the exact testing manifest and stay private to the publisher.
Both providers must advance the source number on each new testing release.
The release body grants no updater trust. A retry reads back existing
assets and skips exact matches. A conflicting versioned asset stops the job.
Only stale rolling replicas and incomplete GitHub starter uploads are replaced
through the release API. Each complete version is retained. The rolling
manifest goes last. During replacement use a verified versioned release
or retry after the signature and manifest agree.

A failed job retains the exact verified directory in `pending-S`. Re-run
the same stream and, for testing, the same nightly tag. This finishes the
pending release before accepting a new build. Check mirror replication if
GitHub lacks the commit. Investigate any missing or regressed primary feed
against retained versioned signatures and the local sequence floor before
resuming. Retire expired pending directories to managed Trash only after
reconciling both providers. Preserve sequence history.

For a bad release, pause publication, review a revert on main and build a
new nightly with a higher version and sequence. Qualify it again before
testing promotion. Never lower the local floor, retag a version, or replay
an expired manifest. Follow the [deployment guide](../skills/checklist/references/deploy.md)
for service recovery and check data compatibility before any rollback.

Run the offline suite in disposable scratch with
`/shared/bin/fleet-task -- python3 -B -m unittest discover -s scripts/release -p 'test_*.py' -v`.
It uses ephemeral keys, synthetic binaries and loopback APIs. Native builds,
a signed Mac application and installed provider readback require separate
qualification.
