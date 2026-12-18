# Agent Workflow Effort Comparison (CL-666 vs CL-631 Baseline)

Before-and-after reproducible comparison on the identical 30-ticket disposable board.

## Run Environment, Pinned Inputs & Host Versions

| Field | Baseline (`CL-631`) | Post-Overhaul (`CL-666`) |
| --- | --- | --- |
| Git commit | `2808ccecd0886aa40719a081454689ead5fc0d32` | `42ea7ef4d97e4b7ba4a1574e5b373e71834f50a1` |
| Server / Client | `0.1.0` / `0.1.0` | `0.1.0` / `0.1.0` |
| MCP protocol | `2026-07-28` | `2026-07-28` |
| PostgreSQL | `19.0` | `19.0` |
| Build profile | `debug` | `debug` |
| Sample counts | 1 warmup + 11 measured | 1 warmup + 11 measured |
| Model time | `0.00 ms` (deterministic driver) | `0.00 ms` (deterministic driver) |
| Disposable board | 2 projects (`SYN`+`SIB`), 30 tickets, 40 notes | Identical `TemplateBoard` fixture |

## Tool Discovery by Role (`tools/list`, Separate from Workflows)

| Role | Tools | Deprecated | HTTP Wire Bytes (Delta) | Client Tools Bytes (Delta) | Service p50/p95 ms | Client p50/p95 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `worker` | 153 -> 167 | 69 -> 0 | 182852 -> 182217 (-0.3%) | 198076 -> 191047 (-3.5%) | 84.47/92.31 -> 44.93/57.57 | 93.71/101.86 -> 53.43/65.57 |
| `coordinator` | 154 -> 168 | 69 -> 0 | 184714 -> 184077 (-0.3%) | 200079 -> 192987 (-3.5%) | 61.19/64.76 -> 34.68/50.54 | 68.12/72.34 -> 41.46/58.42 |
| `reviewer` | 55 -> 69 | 47 -> 0 | 90096 -> 100300 (+11.3%) | 93921 -> 102577 (+9.2%) | 55.23/64.06 -> 33.22/38.44 | 99.15/103.81 -> 79.29/84.50 |

## Legacy-Compatible Workflows (Exact CL-631 Call Sequences)

Identical 9 baseline tool sequences on the same 30-ticket board.

| Workflow | Role | MCP Calls (Delta) | Retries | Wire Resp Bytes (Delta) | Struct Bytes (Delta) | Service p50/p95 ms | Client p50/p95 ms |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `pickup_clean` | `worker` | 6 -> 6 (+0.0%) | 0 -> 0 | 334788 -> 238208 (-28.8%) | 160061 -> 113372 (-29.2%) | 222.74/234.80 -> 219.60/227.97 | 406.40/417.17 -> 484.34/497.51 |
| `pickup_conflict_retry` | `worker` | 3 -> 3 (+0.0%) | 1 -> 1 | 44918 -> 75634 (+68.4%) | 21054 -> 35988 (+70.9%) | 186.75/189.73 -> 124.41/133.75 | 234.52/240.40 -> 215.53/226.25 |
| `resume_worker` | `worker` | 5 -> 5 (+0.0%) | 0 -> 0 | 165640 -> 231844 (+40.0%) | 78348 -> 110488 (+41.0%) | 359.32/413.70 -> 615.14/663.49 | 540.07/594.35 -> 838.69/888.65 |
| `resume_coordinator` | `coordinator` | 4 -> 4 (+0.0%) | 0 -> 0 | 26840 -> 15612 (-41.8%) | 12530 -> 7158 (-42.9%) | 122.19/140.90 -> 138.60/148.10 | 130.00/149.42 -> 145.46/154.83 |
| `ticket_creation` | `coordinator` | 4 -> 4 (+0.0%) | 0 -> 0 | 23018 -> 26338 (+14.4%) | 10670 -> 12251 (+14.8%) | 85.00/88.43 -> 104.88/110.54 | 91.45/96.48 -> 112.74/120.00 |
| `message_and_reply` | `coordinator+worker` | 8 -> 8 (+0.0%) | 0 -> 0 | 166840 -> 199034 (+19.3%) | 78528 -> 94175 (+19.9%) | 248.74/291.58 -> 263.18/282.68 | 308.14/354.57 -> 370.60/416.82 |
| `triage_planning` | `coordinator` | 10 -> 10 (+0.0%) | 0 -> 0 | 95576 -> 99232 (+3.8%) | 44391 -> 46125 (+3.9%) | 442.74/526.19 -> 391.55/411.13 | 508.43/598.71 -> 454.55/477.36 |
| `submission` | `worker` | 4 -> 4 (+0.0%) | 0 -> 0 | 76923 -> 129543 (+68.4%) | 36462 -> 62120 (+70.4%) | 455.69/468.29 -> 611.77/663.06 | 764.43/778.09 -> 1008.60/1057.54 |
| `review` | `reviewer` | 7 -> 7 (+0.0%) | 0 -> 0 | 127688 -> 150024 (+17.5%) | 61001 -> 71710 (+17.6%) | 544.99/629.54 -> 808.42/843.05 | 774.06/857.25 -> 1036.55/1071.95 |

## Post-Overhaul Streamlined Workflows (`v2`) vs CL-631 Baseline

Same user goals with Pass 30-35 tools.

| Workflow | Role | MCP Calls (Delta) | Retries | Wire Resp Bytes (Delta) | Struct Bytes (Delta) | Service p50/p95 ms | Client p50/p95 ms |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `pickup_clean_v2` vs `pickup_clean` | `worker` | 6 -> 2 (-66.7%) | 0 -> 0 | 334788 -> 102043 (-69.5%) | 160061 -> 48457 (-69.7%) | 222.74/234.80 -> 142.75/149.99 | 406.40/417.17 -> 232.27/238.46 |
| `pickup_conflict_retry_v2` vs `pickup_conflict_retry` | `worker` | 3 -> 3 (+0.0%) | 1 -> 1 | 44918 -> 64609 (+43.8%) | 21054 -> 30637 (+45.5%) | 186.75/189.73 -> 107.31/124.77 | 234.52/240.40 -> 199.14/216.54 |
| `resume_worker_v2` vs `resume_worker` | `worker` | 5 -> 4 (-20.0%) | 0 -> 0 | 165640 -> 151479 (-8.5%) | 78348 -> 72074 (-8.0%) | 359.32/413.70 -> 526.54/550.49 | 540.07/594.35 -> 664.59/692.25 |
| `resume_coordinator_v2` vs `resume_coordinator` | `coordinator` | 4 -> 2 (-50.0%) | 0 -> 0 | 26840 -> 24828 (-7.5%) | 12530 -> 11698 (-6.6%) | 122.19/140.90 -> 83.40/88.76 | 130.00/149.42 -> 87.62/93.54 |
| `ticket_creation_v2` vs `ticket_creation` | `coordinator` | 4 -> 1 (-75.0%) | 0 -> 0 | 23018 -> 6700 (-70.9%) | 10670 -> 3121 (-70.7%) | 85.00/88.43 -> 50.29/63.78 | 91.45/96.48 -> 53.49/67.36 |
| `message_and_reply_v2` vs `message_and_reply` | `coordinator+worker` | 8 -> 7 (-12.5%) | 0 -> 0 | 166840 -> 101903 (-38.9%) | 78528 -> 48092 (-38.8%) | 248.74/291.58 -> 226.84/239.08 | 308.14/354.57 -> 368.44/380.90 |
| `triage_planning_v2` vs `triage_planning` | `coordinator` | 10 -> 9 (-10.0%) | 0 -> 0 | 95576 -> 112409 (+17.6%) | 44391 -> 52631 (+18.6%) | 442.74/526.19 -> 375.11/421.63 | 508.43/598.71 -> 481.17/529.63 |
| `submission_v2` vs `submission` | `worker` | 4 -> 5 (+25.0%) | 0 -> 0 | 76923 -> 133533 (+73.6%) | 36462 -> 63903 (+75.3%) | 455.69/468.29 -> 803.14/844.40 | 764.43/778.09 -> 1245.59/1282.17 |
| `review_v2` vs `review` | `reviewer` | 7 -> 6 (-14.3%) | 0 -> 0 | 127688 -> 78818 (-38.3%) | 61001 -> 37445 (-38.6%) | 544.99/629.54 -> 734.28/740.70 | 774.06/857.25 -> 831.80/839.35 |

## Correctness & Usefulness Alongside Speed (AC 2)

| Check | Observed | Requirement |
| --- | --- | --- |
| Lost owner directions (`resume_worker_v2`) | `0` | `0` (`work_resume` -> `work_checkpoint` -> `message_ack(addressed)`) |
| Duplicate effects (`message_and_reply_v2`, `triage_planning_v2`) | `0` | `0` (exact replay yields 1 delivery; bulk assign yields exact 3 members) |
| Stale conflict prevented (`pickup_conflict_retry_v2`) | `true` | `true` (`REVISION_CONFLICT` refused before `work_resume` recovery) |
| Preflight mutated state (`work_validate`) | `false` | `false` (`work_validate` read-only on submit and review) |
| Independent review reached Done (`review_v2`) | `true` | `true` (`verdict=pass`, `completion.completed=true`) |
| All workflow steps succeeded | `true` | `true` |

## Measurements That Cannot Be Directly Compared

- **Streamlined (`v2`) vs baseline tool paths:** `v2` workflows achieve the same goals with Pass 30-35 tools; per-tool regressions are isolated in the Legacy-Compatible table.
- **`ticket_creation_v2` vs `ticket_creation`:** `ticket_creation_v2` measures 1-call Ready creation assuming the Epic ID is already known from startup context, whereas `ticket_creation` also ran `epic_list` + `taxonomy_get`.
- **`resume_worker_v2` vs `resume_worker`:** `resume_worker_v2` additionally injects a signed owner direction and closes it via `message_ack(stage=addressed, response_ref)`.
- **`submission_v2` vs `submission`:** `submission_v2` intentionally adds read-only `work_validate` before `work_submit` (+1 MCP call) to prevent invalid mutations.
- **Zero model time (`model_ms = 0.00`) & debug profile:** Measures HTTPS MCP + PostgreSQL 19 + ObjectStack overhead without LLM inference or release-build SLAs.

## Regression Investigation

| Scope | Subject | Metric | Before | After | Delta | Investigation |
| --- | --- | --- | ---: | ---: | ---: | --- |
| `discovery` | `worker` | `tool_count` | 153.00 | 167.00 | +9.2% | Passes 31-35 added 14 daily-workflow, coordination, preflight, and reconciliation tools while CL-638 removed all deprecated schema fields (69 worker/coordinator, 47 reviewer). |
| `discovery` | `coordinator` | `tool_count` | 154.00 | 168.00 | +9.1% | Passes 31-35 added 14 daily-workflow, coordination, preflight, and reconciliation tools while CL-638 removed all deprecated schema fields (69 worker/coordinator, 47 reviewer). |
| `discovery` | `reviewer` | `tool_count` | 55.00 | 69.00 | +25.5% | Passes 31-35 added 14 daily-workflow, coordination, preflight, and reconciliation tools while CL-638 removed all deprecated schema fields (69 worker/coordinator, 47 reviewer). |
| `discovery` | `reviewer` | `response_wire_bytes` | 90096.00 | 100300.00 | +11.3% | Adding 14 new tools (+25.5%) onto reviewer's smaller 55-tool catalog exceeded CL-638's 47-field cleanup; reviewer discovery service p50 still dropped. |
| `legacy_compatible` | `pickup_conflict_retry` | `response_wire_bytes` | 44918.00 | 75634.00 | +68.4% | CL-650 _checklist.pending_notes appends up to 8 unread-note pointers (~12-20 KB wire/call due to duplicated 212 B AEAD notification_ref in text+structuredContent) plus Pass 35 reconciliation/recovery blocks. |
| `legacy_compatible` | `resume_worker` | `response_wire_bytes` | 165640.00 | 231844.00 | +40.0% | CL-650 _checklist.pending_notes appends up to 8 unread-note pointers (~12-20 KB wire/call due to duplicated 212 B AEAD notification_ref in text+structuredContent) plus Pass 35 reconciliation/recovery blocks. |
| `legacy_compatible` | `resume_worker` | `service_p50_ms` | 359.32 | 615.14 | +71.2% | Per-reply AEAD sealing for 8 _checklist.pending_notes pointers (CL-650), changes_since_prior scanning (CL-644), and addressed-direction evidence checks in debug build. |
| `legacy_compatible` | `resume_coordinator` | `service_p50_ms` | 122.19 | 138.60 | +13.4% | Single-host debug-profile PostgreSQL 19 timing variance plus Pass 35 reconciliation/admission metadata work. |
| `legacy_compatible` | `ticket_creation` | `response_wire_bytes` | 23018.00 | 26338.00 | +14.4% | Pass 34-35 write responses attach reconciliation (CL-661, ~1.5 KB/write), recovery, and terminal closeout (CL-326) safety metadata. |
| `legacy_compatible` | `ticket_creation` | `service_p50_ms` | 85.00 | 104.88 | +23.4% | Single-host debug-profile PostgreSQL 19 timing variance plus Pass 35 reconciliation/admission metadata work. |
| `legacy_compatible` | `message_and_reply` | `response_wire_bytes` | 166840.00 | 199034.00 | +19.3% | CL-650 _checklist.pending_notes appends up to 8 unread-note pointers (~12-20 KB wire/call due to duplicated 212 B AEAD notification_ref in text+structuredContent) plus Pass 35 reconciliation/recovery blocks. |
| `legacy_compatible` | `triage_planning` | `response_wire_bytes` | 95576.00 | 99232.00 | +3.8% | Pass 34-35 write responses attach reconciliation (CL-661, ~1.5 KB/write), recovery, and terminal closeout (CL-326) safety metadata. |
| `legacy_compatible` | `submission` | `response_wire_bytes` | 76923.00 | 129543.00 | +68.4% | CL-650 _checklist.pending_notes appends up to 8 unread-note pointers (~12-20 KB wire/call due to duplicated 212 B AEAD notification_ref in text+structuredContent) plus Pass 35 reconciliation/recovery blocks. |
| `legacy_compatible` | `submission` | `service_p50_ms` | 455.69 | 611.77 | +34.3% | attachment_add stalled-PUT verification/recovery checks (CL-571/CL-573) plus work_submit_prepare and work_validate preflight in submission_v2 (debug build). |
| `legacy_compatible` | `review` | `response_wire_bytes` | 127688.00 | 150024.00 | +17.5% | Pass 34-35 write responses attach reconciliation (CL-661, ~1.5 KB/write), recovery, and terminal closeout (CL-326) safety metadata. |
| `legacy_compatible` | `review` | `service_p50_ms` | 544.99 | 808.42 | +48.3% | Pass 34-35 review contract/evidence checks and closeout/reconciliation assembly (plus read-only work_validate preflight in review_v2) in debug build. |
| `post_overhaul` | `pickup_conflict_retry_v2` | `response_wire_bytes` | 44918.00 | 64609.00 | +43.8% | CL-650 _checklist.pending_notes appends up to 8 unread-note pointers (~12-20 KB wire/call due to duplicated 212 B AEAD notification_ref in text+structuredContent) plus Pass 35 reconciliation/recovery blocks. |
| `post_overhaul` | `resume_worker_v2` | `service_p50_ms` | 359.32 | 526.54 | +46.5% | Per-reply AEAD sealing for 8 _checklist.pending_notes pointers (CL-650), changes_since_prior scanning (CL-644), and addressed-direction evidence checks in debug build. |
| `post_overhaul` | `triage_planning_v2` | `response_wire_bytes` | 95576.00 | 112409.00 | +17.6% | Atomic task_bulk_edit audit rows + triage_overview + Pass 35 reconciliation blocks (+1.5 KB/write) add ~17 KB while cutting calls (-10.0%) and lowering service p50. |
| `post_overhaul` | `submission_v2` | `mcp_calls` | 4.00 | 5.00 | +25.0% | Intentionally adds read-only work_validate preflight before work_submit (+1 call) to catch missing proof or blockers before mutating state. |
| `post_overhaul` | `submission_v2` | `response_wire_bytes` | 76923.00 | 133533.00 | +73.6% | CL-650 _checklist.pending_notes appends up to 8 unread-note pointers (~12-20 KB wire/call due to duplicated 212 B AEAD notification_ref in text+structuredContent) plus Pass 35 reconciliation/recovery blocks. |
| `post_overhaul` | `submission_v2` | `service_p50_ms` | 455.69 | 803.14 | +76.2% | attachment_add stalled-PUT verification/recovery checks (CL-571/CL-573) plus work_submit_prepare and work_validate preflight in submission_v2 (debug build). |
| `post_overhaul` | `review_v2` | `service_p50_ms` | 544.99 | 734.28 | +34.7% | Pass 34-35 review contract/evidence checks and closeout/reconciliation assembly (plus read-only work_validate preflight in review_v2) in debug build. |

## Agreed Budget Guards (`workflow_effort_compare`)

Enforced by non-ignored `workflow_effort_budget_guards_single_run` (skips when `CHECKLIST_TEST_DATABASE_URL` is unset).

| Role | Max Tools | Max Deprecated | Max Wire Bytes | Max Client Tools Bytes | Measured Wire Bytes |
| --- | ---: | ---: | ---: | ---: | ---: |
| `worker` | 175 | 0 | 195000 | 205000 | 182217 |
| `coordinator` | 176 | 0 | 197000 | 207000 | 184077 |
| `reviewer` | 75 | 0 | 112000 | 115000 | 100300 |

| Workflow (`v2`) | Max MCP Calls | Max Retries | Max Wire Bytes | Max Service p50 (ms) | Measured Wire / p50 ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| `pickup_clean_v2` | 2 | 0 | 120000 | 450 | 102043 / 142.75 |
| `pickup_conflict_retry_v2` | 3 | 1 | 78000 | 400 | 64609 / 107.31 |
| `resume_worker_v2` | 4 | 0 | 165000 | 1100 | 151479 / 526.54 |
| `resume_coordinator_v2` | 2 | 0 | 28000 | 350 | 24828 / 83.40 |
| `ticket_creation_v2` | 1 | 0 | 10000 | 250 | 6700 / 50.29 |
| `message_and_reply_v2` | 7 | 0 | 120000 | 700 | 101903 / 226.84 |
| `triage_planning_v2` | 9 | 0 | 130000 | 950 | 112409 / 375.11 |
| `submission_v2` | 5 | 0 | 155000 | 1800 | 133533 / 803.14 |
| `review_v2` | 6 | 0 | 95000 | 1600 | 78818 / 734.28 |

## Unresolved Limitations

- **No live LLM or provider inference observed:** `model_ms` is `0.00 ms`; token savings are inferred from serialized MCP payload bytes, not observed provider billing or reasoning turns.
- **No live T3 container wake or macOS Secure Enclave app turn in this benchmark:** Host delivery and native Mac routes are qualified separately (`pass36_host_delivery`, `CL-664`).
- **Per-reply `_checklist.pending_notes` amplification (CL-650 follow-up):** When a worker holds unread notes, `_checklist.pending_notes` (up to 8 items) repeats a ~212 B AEAD `notification_ref` in both `item.notification_ref` and `item.read_route.arguments.notification_ref` across both `content[0].text` and `structuredContent` (~12-20 KB wire/call). Compacting `read_route` would cut another ~60-80 KB from multi-step worker workflows.
- **Cross-workspace file-scope handoff limitation (CL-665):** Offering a file-scoped claim across different workspaces via `work_handoff_accept` currently hits `file_scope_proof_invalid` because `file_scopes.rs` does not resolve offered scopes when `args["file_scopes"]` is omitted; same-workspace handoff works cleanly.
- **Debug build timings:** Durations reflect `debug` binaries on one loopback host; re-measure after release deployment.

## Reproduction

```sh
CHECKLIST_TEST_DATABASE_URL="postgres://postgres@127.0.0.1:<port>/postgres" \
  CHECKLIST_EFFORT_OUT_DIR=<scratch-dir> CHECKLIST_EFFORT_GIT_SHA=$(git rev-parse HEAD) \
  cargo test --locked --manifest-path server/Cargo.toml -p checklist-difftest \
    --test workflow_effort generate_workflow_effort_baseline -- --ignored --nocapture

CHECKLIST_TEST_DATABASE_URL="postgres://postgres@127.0.0.1:<port>/postgres" \
  CHECKLIST_EFFORT_LEGACY_JSON=<scratch-dir>/workflow-effort-baseline.json \
  CHECKLIST_EFFORT_OUT_DIR=docs/server CHECKLIST_EFFORT_GIT_SHA=$(git rev-parse HEAD) \
  cargo test --locked --manifest-path server/Cargo.toml -p checklist-difftest \
    --test workflow_effort_compare generate_workflow_effort_comparison -- --ignored --nocapture
```
