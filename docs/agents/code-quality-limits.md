# Code quality limits (owner direction, 2 December 2026)

Full text of the rules that the [project instructions](../../AGENTS.md) summarize under Code quality limits. CL-620 moved this text from AGENTS.md word for word; only link paths changed.

Owner: "maximum file sizes, maximum complexity, to avoid dead code, and reuse code where can while keeping things modular ... make them strict
for builds where exceptions can only be done where needed not just for easier adjustments" and "a crate should have proper limits too".
These limits apply to all code in `server/` and `apps/macos/`, with web JS limits for `apps/web/` enforced by `fleet-quality` and `.quality.toml`. The build fails on a violation; a run never hands in a violation.

| Unit | Rust | Swift | Web JS | Basis |
| --- | --- | --- | --- | --- |
| Source file | 500 lines | 400 lines | 400 lines | Keep the Rust limit. SwiftLint warns at 400. Web JS aligned to 400 via `.quality.toml` `[limits.javascript]` (owner decision, 28 December 2026, 3:20 PM MST; CL-1017 Human Request `b7d649bc-7a60-4c91-9530-badd96358a32`, `web_file_size_limit = align_to_400`). |
| Test file | 700 lines | 700 lines | 400 lines | Keep the Rust/Swift project limit; `fleet-quality` default for JS tests. |
| SQL migration file | 400 lines | | | Keep the project limit. |
| Function or method | 60 code lines | 50 code lines | 60 code lines | Keep Rust below Clippy's 100. SwiftLint warns at 50. `fleet-quality` default for JS. |
| Cognitive complexity per function | 15 | 15 | | SonarSource uses 15. Clippy defaults to 25. |
| Cyclomatic complexity per function | | 10 | 12 | SwiftLint warns at 10; `fleet-quality` default for JS. |
| Function arguments | 6 | 5 | | Keep Rust below Clippy's 7. SwiftLint warns at 5. |
| Block nesting depth | 3 | 3 | | Clippy documents 3 as an example. Apply the same ceiling to Swift. |
| Type body | | 250 code lines | | SwiftLint warns at 250. |
| Type nesting depth | | 1 | | SwiftLint warns above one enclosing type. |
| Function nesting depth | | 2 | | SwiftLint warns above two enclosing functions. |
| Crate or module, non-test source | 5,000 lines | 5,000 lines | | The measured median was 2,562 lines and 43 of 53 Rust crates were below 5,000. |
| Test target | 5,000 lines | 5,000 lines | | Keep the project limit. |

- Crates: one crate owns one area. Area crates depend only on the core crates and the dependencies listed in the crate map of
  `docs/server/architecture.md`; the checker refuses any other workspace dependency. No grab-bag `utils` or `common` crate.
- Dead code: rustc `unused`, `dead_code`, `unreachable_code` and `unreachable_pub` are errors. No unused dependency, no unused public item
  across the workspace, no commented-out code, no production item that only a test uses. Swift builds use `-warnings-as-errors`.
- Reuse: a block of 20 or more identical lines (after whitespace and comment normalization) in two places fails. Put the shared code in the
  lowest crate or module that owns the concept, and call it from both places.
- Suppression: `#[allow]` is an error (`clippy::allow_attributes`). The only suppression is `#[expect(<lint>, reason = "...")]` on one item,
  and each one needs a matching entry in `quality/exceptions.toml`. The checker fails on an entry without code and on code without an entry.
- Exceptions (`quality/exceptions.toml`): each entry names the path or item, the rule, a cap (the measured value; it can never grow), the
  reason, the date and the independent review that approved it. Allowed reasons only: generated code; a migration already applied to a
  deployed store; a verbatim external format or captured fixture that must stay byte-exact; one declarative table whose entries must be read
  and changed together; a signature that an external trait or API forces. "Easier", "faster", "temporary", "only a test" and "needs a
  refactor" are not reasons. An exception is the last choice after a split or a reuse was tried, and the entry says why they failed.
- Baseline: until the quality refactor finishes, `quality/baseline.toml` lists the violations that existed on 2 December 2026. A new
  violation, or a growth of a listed one, fails at once. The baseline only shrinks and is empty before the server 9A security review.
- The legacy local Swift/SQLite app (`Sources/`, `Tests/`, `Package.swift`, `Packages/ChecklistShared/` at the repository root) retired at cutover 10B and was removed from the active tree on 28 December 2026 when the owner ended the rollback window (CL-1017/CL-1022; preserved in git history).
- Checks: `quality` runs in `cargo test --workspace`, `server/scripts/check.sh`, the service gates, `apps/macos/scripts/check.sh` and the staged-tree
  commit check; `/shared/quality/fleet-quality check --changed` also checks changed files and `agents-md` budgets, and `apps/web/` runs `node --test apps/web/*.test.js`. Never skip quality checks, and never edit the limits, the baseline or an exception to make a change pass.

## SQL plan build guard (CL-691)

Every production SQL query and schema function in `server/` must stay cataloged and pass production-shaped PostgreSQL 19 query-plan checks before merge or deploy.

- **Catalog completeness (`checklist-quality` / `checklist-quality-sql`):** Every non-test `sqlx` call site must resolve statically to concrete SQL recorded in `server/sql/catalog.json` (regenerated with `server/scripts/update-sql-catalog.sh`), or provide representative concrete variants via `#[cfg(test)] fn sql_variants()` in the same module (for `QueryBuilder` or runtime `format!` predicates). Every `checklist` schema SQL/PL/pgSQL function defined in migrations must have a matching `@migration_hash` in `server/sql/function_statements.sql`. New, changed, stale, or unresolvable SQL fails `checklist-quality`.
- **Production-shaped planner gate (`sql_plans`):** `server/crates/checklist-difftest/tests/sql_plans.rs` (selected by `server/scripts/affected.sh` whenever any `.sql` file, migration, `server/sql/*` file, or Rust file with a `sqlx` call site changes) seeds a disposable PostgreSQL 19 database using `server/sql/production-stats.json` + `pg_restore_relation_stats()` + `pg_restore_attribute_stats()`, verifies live `pg_get_functiondef()` hashes against `server/sql/function_statements.sql`, and runs `EXPLAIN (GENERIC_PLAN)` and representative custom literal plans on every cataloged and function statement.
- **Forbidden plan shapes:** Large-table sequential scans (`> 10,000` rows), correlated SubPlan sequential scans (`> 1,000` rows), `uuid` columns compared as `::text` in scan/join filters, unpruned `events` partition `Append`/`Merge Append` (`>= 4` partitions without `occurred_at` partition pruning), filter-heavy or unindexed ordered walks, worst-node cost `> 50x` top cost (`limit_hope`), `Sort` or `Hash` over `50,000` rows, and large seq-scanned `Nested Loop` inner sides (`> 1,000` rows).
- **Allowlist (`server/sql/plan-allowlist.toml`):** Only tracked legacy exceptions are permitted, each with `{id, rule, reason, ticket, max_worst_cost}`. Stale entries (once fixed) and cost regressions above `max_worst_cost` fail `sql_plans`. Never add an allowlist entry to hide a new regression.
