# Checklist code quality

`AGENTS.md` and its [code quality limits](../docs/agents/code-quality-limits.md) define the limits for `server/` and `apps/macos/`. The legacy Swift package at the repository root remains frozen until 10B. The checker compares the root package inputs to their recorded SHA-256 digest.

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

From the repository root, use the persistent Cargo lane and the pinned toolchain.

```sh
export CARGO_TARGET_DIR="$PWD/server/target/lane-quality"
export CARGO_BUILD_JOBS=4 CARGO_NET_OFFLINE=true
nice -n 10 sh server/scripts/check-quality.sh
```

The checker is a normal workspace member. `cargo test --workspace` includes its repository
audit. The server check runs the audit before affected tests and still denies ordinary
Clippy warnings outside the ratchet. The service runner checks
source before upload, then collects compiler diagnostics in the Linux build lane from
the uploaded source before building service fixtures or test binaries. The service runner
also collects the assembled profile for gates that use it. The separate quality archive
leaves paired reference drivers' original Rust candidate and digest intact. Paired captures
may pin the quality archive with `quality_inputs_sha256` from
`server/scripts/service-gates.sh --quality-input-digest`. For an older reference with no
quality digest, the runner compares its Rust digest with the live checkout and reports
that the quality inputs come from the current dispatch. Captures from before the checker
must be regenerated.

The check collects ordinary Rust diagnostics and treats warnings and unfulfilled lint
expectations as errors in strict mode. It forces tracked Clippy warnings to measure
findings against the thresholds in `server/clippy.toml` and the quality registries. If
the source audit finds a tracked Rust `#[expect]`, a second pass forces Rust diagnostics.
An expectation belongs on a leaf item, such as a function, associated item, struct,
enum, constant or static. The checker attributes each forced diagnostic to the closest
leaf expecting its lint at the outermost compiler-reported macro call site. It includes
nested functions and repeated expansions. If a conditional expectation can hand the lint
back to an enclosing leaf, both caps are checked. A forced Rust diagnostic absent from
the ordinary pass must have a provable owner. Workspace lint levels remain at `deny`,
and the staged-tree check also runs `cargo fmt --all --check`.

Pass `--clippy-json PATH` directly to the checker to read a completed Cargo Clippy stream
from the same snapshot. Repeat the option to merge host and Linux streams. Label a partial
stream as `--clippy-json TRIPLE:PROFILE=PATH`, where the profile is `default` or
`assembled-3i`. An unlabelled input declares complete coverage. The launcher collects
host diagnostics and accepts repeatable `--clippy-target TRIPLE` options.
`--clippy-assembled` adds the assembled profile. Unmeasured compiler configurations remain
pending. A full comparison requires every recorded configuration. Phase A compiler
entries without labels came from the default profile on Apple Silicon.
`--source-only` runs the source checks without compiling the workspace.

`python3 quality/inventory.py > /path/to/candidate.toml` collects both profiles on the host
and any installed Linux packaging targets, then writes the measured inventory. It reports missing
`aarch64-unknown-linux-musl` or `x86_64-unknown-linux-musl` targets and fingerprints the
inputs before and after collection. Collect any missing targets as part of Linux
qualification. The inventory does not change the checked-in registries.

## Baseline ratchet

`baseline.toml` records each finding by rule and stable subject. The checker fails on growth,
unregistered findings, duplicate keys and stale entries. Existing `#[allow]` attributes and
invalid `#[expect]` attributes fail even if the initial inventory recorded them.

When a subject moves, name it in `quality/moves/<lane>.toml`. At landing, remove the old key
and register the new key with its measured cap at or below the cap on the old key. Keep the same
rule and origin. A move must be one-to-one.

```toml
[[move]]
rule = "source-file-lines"
from = "server/crates/old/src/old.rs"
to = "server/crates/new/src/new.rs"
```

Add ownership for new workspace members in `quality/crates.d/<lane>.toml`. The checker
merges these rows into the marked architecture table and rejects duplicate owners or unknown
dependency targets.

```toml
[crates.checklist-area]
area = "The domain or service area the crate owns"
dependencies = ["checklist-domain"]
dev-dependencies = []
```

### Staged commit check

Run this from the root checkout. The export reads the index and the previous caps come from
`HEAD`. The tracked Swift digest covers `Package.swift`, `Package.resolved`, `Sources/`,
`Tests/` and `Packages/ChecklistShared/`. Compare the digest to the accepted copy to keep
the freeze in force through cutover 10B.

```sh
set -eu
repo=$(pwd)
staged=$(mktemp -d "${TMPDIR:-/tmp}/checklist-staged-quality.XXXXXX")
mkdir "$staged/tree"
git checkout-index --all --prefix="$staged/tree/"
git show HEAD:quality/baseline.toml > "$staged/baseline.toml"
git show HEAD:quality/exceptions.toml > "$staged/exceptions.toml"
if git cat-file -e HEAD:quality/legacy-swift.sha256 2>/dev/null; then
    git show HEAD:quality/legacy-swift.sha256 > "$staged/legacy-swift.sha256"
    cmp "$staged/legacy-swift.sha256" "$staged/tree/quality/legacy-swift.sha256"
fi
(cd "$staged/tree/server" && cargo fmt --all --check)
CARGO_TARGET_DIR="$repo/server/target/lane-quality" CARGO_BUILD_JOBS=4 CARGO_NET_OFFLINE=true \
    nice -n 10 perl -e 'alarm shift; exec @ARGV or die $!' 1800 \
    sh "$staged/tree/server/scripts/check-quality.sh" \
    --previous-baseline "$staged/baseline.toml" \
    --previous-exceptions "$staged/exceptions.toml" --clippy-assembled
```

Include installed Linux packaging targets with `--clippy-target`, or supply labelled
Linux JSON captured from the same export when the host lacks those targets.

## Exceptions

An exception names a rule and an exact subject. It records the measured cap, approved reason, why splitting or reuse could not solve the issue, date, and independent review. The allowed reasons are `generated`, `applied-migration`, `verbatim-format-or-fixture`, `declarative-table`, and `required-external-signature`. The checker rejects other reasons, missing fields, mismatched entries and growth beyond cap. Use the same stable subject as the finding. An exception for a Rust lint also needs the matching item-level `#[expect]` and its reason. Remove exceptions whose corresponding code or violation is gone.
