# Stack and release decisions

Registry pins below are the newest stable entries observed on 1 December 2026. Links point
to the crates.io version records used in the check. Pin these direct dependencies in the
workspace and commit the resolved lockfile. Use `--locked` in release and CI.

| Dependency | Pin | Reason |
|---|---:|---|
| tokio | [1.54.1](https://crates.io/api/v1/crates/tokio/1.54.1) | Async runtime, timers and bounded task supervision. |
| axum | [0.8.9](https://crates.io/api/v1/crates/axum/0.8.9) | Typed HTTP routes, extractors and streaming responses. |
| tower-http | [0.7.1](https://crates.io/api/v1/crates/tower-http/0.7.1) | Request limits, deadlines and structured tracing with explicit route exceptions. |
| sqlx | [0.9.1](https://crates.io/api/v1/crates/sqlx/0.9.1) | PostgreSQL pool, checked queries, LISTEN and embedded forward SQL migrations. |
| sqlx-cli | [0.9.1](https://crates.io/api/v1/crates/sqlx-cli/0.9.1) | CI-only checked-query preparation. |
| aws-sdk-s3 | [1.163.0](https://crates.io/api/v1/crates/aws-sdk-s3/1.163.0) | SigV4 presigned PUT/GET, HEAD, checksums and exact version locators. |
| aws-config | [1.13.4](https://crates.io/api/v1/crates/aws-config/1.13.4) | Build an explicit S3 endpoint, region and credentials provider without implicit host discovery. |
| rmcp | [3.12.0](https://crates.io/api/v1/crates/rmcp/3.12.0) | Official MCP models, tools and Streamable HTTP/stdio transports. |
| serde | [1.0.229](https://crates.io/api/v1/crates/serde/1.0.229) | Typed JSON serialization and validated payloads. |
| serde_json | [1.0.154](https://crates.io/api/v1/crates/serde_json/1.0.154) | Bounded JSON interchange and stored structured fields. |
| serde_jcs | [0.4.0](https://crates.io/api/v1/crates/serde_jcs/0.4.0) | RFC 8785 canonical JSON for command and owner signatures. |
| tikv-jemallocator | [0.7.0](https://crates.io/api/v1/crates/tikv-jemallocator/0.7.0) | Linux allocator with resident/allocated telemetry. macOS uses system malloc. |
| rustls | [0.23.46](https://crates.io/api/v1/crates/rustls/0.23.46) | TLS with native OpenSSL excluded. |
| axum-server | [0.9.2](https://crates.io/api/v1/crates/axum-server/0.9.2) | HTTPS listener with live certificate rollover. |
| reqwest | [0.13.5](https://crates.io/api/v1/crates/reqwest/0.13.5) | Outbound clients with streaming bodies and custom CA support. |
| figment | [0.10.19](https://crates.io/api/v1/crates/figment/0.10.19) | Merge typed defaults, TOML and prefixed environment configuration. |
| tracing | [0.1.44](https://crates.io/api/v1/crates/tracing/0.1.44) | Structured spans and fields. |
| tracing-subscriber | [0.3.23](https://crates.io/api/v1/crates/tracing-subscriber/0.3.23) | Redacted JSON logs, filtered by role and subsystem. |
| metrics | [0.25.1](https://crates.io/api/v1/crates/metrics/0.25.1) | Counter, gauge and histogram API. |
| metrics-exporter-prometheus | [0.19.0](https://crates.io/api/v1/crates/metrics-exporter-prometheus/0.19.0) | Prometheus registry exposed on the internal listener. |
| p256 | [0.14.0](https://crates.io/api/v1/crates/p256/0.14.0) | Verify P-256 owner-device and attestor signatures. |
| sha2 | [0.11.3](https://crates.io/api/v1/crates/sha2/0.11.3) | SHA-256 for payload and object digests. |
| hmac | [0.13.0](https://crates.io/api/v1/crates/hmac/0.13.0) | Verify opaque credential digests and other keyed records. |
| subtle | [2.6.1](https://crates.io/api/v1/crates/subtle/2.6.1) | Constant-time comparisons for verifiers. |
| uuid | [1.29.3](https://crates.io/api/v1/crates/uuid/1.29.3) | Parse identifiers and generate v4 command/object IDs. |
| time | [0.3.55](https://crates.io/api/v1/crates/time/0.3.55) | UTC date/time and RFC 3339 wire forms. |
| secrecy | [0.10.3](https://crates.io/api/v1/crates/secrecy/0.10.3) | Prevent accidental debug output of credential material. |
| clap | [4.6.10](https://crates.io/api/v1/crates/clap/4.6.10) | Stable CLI parser and subcommands. |
| cargo-zigbuild | [0.24.1](https://crates.io/api/v1/crates/cargo-zigbuild/0.24.1) | Pinned release build helper for both Linux musl targets. |
| ring | [0.17.14](https://crates.io/api/v1/crates/ring/0.17.14) | Single Rustls signing and crypto provider across server, SQL and S3 client. |

Use [Rust 1.100.1](https://blog.rust-lang.org/2026/11/27/Rust-1.100.1/) in
`server/rust-toolchain.toml`. The newest declared MSRV among the pins with one reported
was 1.94.1. Use [PostgreSQL 19.0](https://www.postgresql.org/support/versioning/) as the
initial database build, major 19. Apply later 19.x security releases through deployment
review. Reviewed both links on 1 December 2026.

Use SQLx with defaults disabled and features `runtime-tokio,tls-rustls-ring,postgres,
migrate,macros,uuid,time,json`. Use `tls-rustls-ring` for axum-server and
`rustls-no-provider` for reqwest with the shared Ring provider installed. Store checked-query metadata with the query that uses it.
CI runs `cargo sqlx prepare --check --workspace` against the PostgreSQL schema in a
disposable database. The embedded migration ledger applies forward migrations before
readiness. A backup and restore rehearsal precedes an incompatible schema change.

Use the AWS SDK for explicit presigning and object operations. Keep the default object
region and service-specific configuration explicit. Disable fallback to instance
metadata or a developer credentials profile. Generate presigned requests against the
advertised object origin. Keep the server operations client on the private endpoint.
Skip the SDK's optional SigV4a, SSO and default TLS features. Provide the HTTP client
with the Ring provider and configured trust (the shared Smithy runtime connector). Verify the exact client feature graph in
phase 2. [AWS S3 SDK](https://docs.rs/aws-sdk-s3/1.163.0/aws_sdk_s3/) checked 1 December
2026. The alternative [object_store 0.14.2](https://crates.io/api/v1/crates/object_store/0.14.2)
was checked on the same date. The AWS SDK makes operation-specific signing,
conditions and versioned copy/delete explicit. Its cold and loaded memory must pass the
same server budget. Pin Garage 2.6.0 from the [phase 1 comparison](object-store-comparison.md).
It passed the measured basic presigned, prefix, lifecycle and restart cases without
object tags. Keep retention, hold and ownership metadata in PostgreSQL. The
current local bundle already uses Garage 2.6.0. Require distinct private bucket
roles for managed bytes, portable exports and operator recovery, with separate
recovery access. Use prefix-only expiry on released Trash. No tag-supported
backend feature is required.
The [object contract](objects.md#serving-path) requires a separate enforcing edge
and exact serving-path qualification before releasing grants.

Use one TLS trust configuration per endpoint. A packaged Linux client trusts explicitly
configured system PEM roots. The Mac app uses platform trust and an owner-installed local
CA for local deployments if needed. Require verified names and certificate chains for
HTTPS and any DB/S3 connection that leaves its private host or sidecar network. Caddy may
terminate TLS on Nalgrove. Allow only the [deployed route set](architecture.md#network-route-and-log-boundary)
through that private listener and strip untrusted forwarded identity. Authentication
comes from the application credential or exact signed transfer grant.
Figment precedence is compiled defaults, one TOML file, then `CHECKLIST_SERVER_` environment
overrides. Read secret file paths from config. Bind and endpoint errors fail startup. Use
private owner credential files and Secure Enclave signing on Mac and private file/descriptor
storage on Linux. Avoid desktop keyring daemons in containers.

Use RMCP with defaults narrowed to the wire features in the [API](api.md). The modern
transport and its compatibility mode are qualification gates. No JSON-RPC adapter may
bypass the crate's command dispatcher. Preserve stored event times as UTC and use an
absolute monotonic timer for deadlines. Prometheus has a fixed metric label vocabulary.
Log route templates, bounded error codes, timing and correlation IDs without body text,
authorization headers, presigned query strings or filesystem paths.

## Build matrix

Use `cargo zigbuild --locked --release --target x86_64-unknown-linux-musl` and the same
command with `aarch64-unknown-linux-musl`. Pin Zig 0.15.2 and cargo-zigbuild as above.
Set the target C compiler and archiver consistently for Ring and jemalloc. Set
`-C target-feature=+crt-static` for Linux in target config. Keep an explicit CA bundle
in the runtime image. In each native Linux runner run `readelf -lW` and `readelf -dW`
on both shipped binaries. Reject an interpreter or a NEEDED shared library. Run both
architectures natively for startup, TLS, PostgreSQL and S3 smoke tests. QEMU can
supplement compile validation. It supplies no memory or throughput gate.

Build `aarch64-apple-darwin` and `x86_64-apple-darwin` with `cargo build --offline
--locked --release --target` on a Mac with Xcode, `MACOSX_DEPLOYMENT_TARGET=14.0` and
`CARGO_PROFILE_RELEASE_STRIP=none`. Run `cargo fetch --locked --target <target>` first,
so the offline build has every crate that `Cargo.lock` added. The stripping setting
applies to the Mac build only (CL-699, 16 December 2026). Cargo's release default
`strip = "debuginfo"` writes proc-macro dylibs and build scripts that the dyld of
macOS 27.0.1 with Xcode SDK 27.3 (`ld-27200`) rejects ("mis-aligned LINKEDIT string
pool"), and the build then fails with `E0463` for `zerofrom_derive` and `tokio_macros`.
The workspace release profile keeps Cargo's default, so Linux release binaries are
still stripped. `apps/macos/scripts/deploy_mac.sh <commit> --check-only --cli` runs the
aarch64 build in the fixed warm Rust lane on adama ([Mac app flow](../mac-app-flow.md)).
Merge each executable with `lipo -create` before code signing. Run `lipo -archs`,
`codesign --verify --strict` and an HTTPS health/CLI smoke on each supported
architecture. A missing native architecture blocks the corresponding qualification.
No Linux static-link requirement applies to Mach-O. Sources checked 1 December 2026.
[Zig release](https://ziglang.org/download/),
[cargo-zigbuild targets](https://github.com/rust-cross/cargo-zigbuild),
[Rust target support](https://doc.rust-lang.org/rustc/platform-support.html).


## Owner device prompts (4 December 2026)

The owner requires the paired Mac app to reconnect automatically and use its Secure Enclave
signing key without Touch ID, passwords or other user-presence prompts. The same device key
signs owner actions and the cutover approval. Promotion registers the device, then the app
obtains its first refresh credential with that key. Any program running as the owner on the
Mac can read the credential record and use the key. This is the same account-level exposure
as the legacy Mac service and CL-374. See [owner devices](auth.md#owner-devices).
