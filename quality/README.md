# Checklist code quality

`AGENTS.md` defines the limits for `server/` and `apps/macos/`. The legacy Swift package at the repository root remains frozen until 10B. This checker does not scan the legacy package.

## Limits and enforcement

| Limit | Check |
| --- | --- |
| Rust and Swift production files, 500 physical lines | `source-file-lines`. A mixed Rust file containing production code uses the source file limit. |
| Rust and Swift test files, 700 physical lines | `test-file-lines`. Cargo target reachability also identifies test-only module files outside conventional test directories. The scanner measures the separate Cargo gate templates. |
| SQL migration files, 400 physical lines | `migration-lines`. Other SQL participates in the commented-code and copy checks. |
| Code lines per function or method, 60 | Clippy `too_many_lines`. `swift-function-lines` counts nonblank code from the declaration through the closing brace. |
| Complexity per function, 15 | Clippy `cognitive_complexity`. `swift-complexity` counts branches, switch arms, catches, ternaries, and short-circuit operators. |
| Arguments per function or method, 6 | Clippy `too_many_arguments` and `swift-arguments`. Swift uses top-level parameters in the declaration. |
| Block depth, 4 | Clippy `excessive_nesting` and `swift-nesting`. The Swift count starts inside the function body. |
| Non-test source per Rust crate or Swift module, 10,000 lines | `rust-crate-lines` and `swift-module-lines` use target ownership and omit test-only source. |
| Test source per binary, 5,000 lines | `rust-test-target-lines` and `swift-test-target-lines`. Shared support counts in each target that compiles it. Rust unit binaries count test source and test-only modules. |
| Workspace dependency directions | `unmapped-crate` and `unlisted-workspace-dependency` use Cargo workspace dependency paths and the architecture permissions. |
| Unused dependencies and public items | `unused-dependency`, `rust-unused-public`, and `rust-production-test-only`. Rust compiler lints `unused`, `dead_code`, `unreachable_code`, and `unreachable_pub` check the compiled tree. Swift uses `-warnings-as-errors`. |
| Commented-out code | `commented-code` checks non-documentation comment text for source syntax. |
| Identical normalized blocks, 20 or more lines | `copied-block` omits comments and blank lines, normalizes whitespace outside literals, and verifies matching text after finding candidates. |
| Attribute suppressions | Clippy `allow_attributes` and `allow_attributes_without_reason`. The checker rejects `#[allow]` and requires a reason and exact registry match for each `#[expect]`. `unfulfilled_lint_expectations` is an error under `-D warnings`. |

Cargo metadata supplies Rust target roots and workspace membership. The Swift scanner reads the declarative targets, paths and exclusions in `apps/macos/Package.swift`. The name and commented-code checks are source audits and can need human review for same-name declarations, wildcard reexports, and macro expansion. Swift counts lexical code across `#if` branches. Build diagnostics cover the host and the features used for that Clippy run.

## Run it offline

Phase A uses a standalone package under `quality/`. The parent Cargo workspace currently includes `server/crates/*` and rejects a nested workspace at that location. B1 moves the package to `server/crates/checklist-quality` as a normal member and makes the crate map in `docs/server/architecture.md` machine-readable. That document is the source of truth. `quality/crates.toml` is its Phase A copy.

From the repository root, build into the persistent quality lane and audit the tree.

```sh
CARGO_TARGET_DIR="$PWD/server/target/lane-quality" \
  cargo build --offline --locked --manifest-path quality/checklist-quality/Cargo.toml --release
server/target/lane-quality/release/checklist-quality --root "$PWD"
```

Pass `--clippy-json PATH` for a complete audit with the Rust diagnostic stream. The input must contain a successful Cargo `build-finished` event from the same source snapshot. A lint expectation needs a fresh compiler measurement in this mode. The Phase A source-only scan reports the number of entries that still require the Clippy stream. Cargo Clippy itself uses the thresholds in `quality/clippy/clippy.toml` during Phase A. Apply the planned lint set with `--force-warn` when collecting measurements and `-D` when enforcing. The reference command is in the phase report.

## Baseline ratchet

`baseline.toml` records findings by rule and stable subject. A cap is the measured amount when the baseline was set. A finding above its cap, an unregistered finding, a duplicate key, or an entry without matching code fails the audit. `#[allow]` and `#[expect]` without a reason fail even if the initial inventory records them. Remove entries when the corresponding finding is gone. Pass `--previous-baseline PATH` with the prior accepted baseline to reject added keys and cap increases. Pass `--previous-exceptions PATH` to reject increases to accepted exception caps. B1 adds these comparisons to the commit path and makes the Rust measurement stage required where the full audit runs.

`--emit-baseline` prints a measured inventory. Redirect it into a candidate artifact and inspect the diff before editing the checked-in baseline. Writing a fresh inventory over an accepted baseline would discard the record of which caps may only shrink.

## Exceptions

An exception names a rule and an exact subject. It records the measured cap, approved reason, why splitting or reuse could not solve the issue, date, and independent review. The allowed reasons are `generated`, `applied-migration`, `verbatim-format-or-fixture`, `declarative-table`, and `required-external-signature`. The checker rejects other reasons, missing fields, mismatched entries and growth beyond cap. Use the same stable subject as the finding. An exception for a Rust lint also needs the matching item-level `#[expect]` and its reason. Remove exceptions whose corresponding code or violation is gone.
