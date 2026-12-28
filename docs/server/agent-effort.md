# Measure agent work per completed ticket

Run on demand in this checkout with Node 22 or later. Feed **only** scoped event metadata. Never pass raw conversations, credentials or owner content. The report starts no models, polls no service and reads no host store. It measures recorded usage, not charges.

## Compare the same work

From the repository root, run the saved dispatch, failed check, follow-up, notification burst and independent review through the new helpers.

```sh
cd scripts/agent_effort
node --input-type=module -e "import {replay} from './round.mjs'; for (const row of replay('after')) console.log(JSON.stringify(row))" | node report.mjs before.jsonl - --complete
node --test *.test.mjs
```

The frozen sample and replay use **synthetic** counters and timestamps. They test accounting and workflows. Never extrapolate their token or time deltas to production. To test sensitivity replace `after` with `noisy`. To measure a real round use `node report.mjs events.jsonl` or compare two files with the same completed project and ticket aliases. Omit `--complete` for open or partial periods. Use comparable workloads, host versions and model mixes.

## Event contract

One JSON object per line. Use stable local aliases for project and ticket, and a unique event ID per project and kind. Use a public model name and a role of worker, coordinator, reviewer or unknown. `at` is milliseconds on one clock. Emit start once per actual agent start, including children later archived. Include an event for each distinct checklist call, plus a fullRead marker if applicable. Mark human-visible routine notices and unavoidable hostNotice events separately. Record failedCheck and rework. Emit done only for confirmed completion. Supply a unique response ID for each actual usage record. Retry with the same ID only for a replay of the same event.

```jsonl
{"project":"demo","ticket":"one","role":"worker","model":"example","kind":"start","id":"s","at":1}
{"project":"demo","ticket":"one","role":"worker","model":"example","kind":"codex","response_id":"r","at":2,"usage":{"input_tokens":900,"cached_input_tokens":600,"output_tokens":40}}
{"project":"demo","ticket":"one","role":"reviewer","model":"example","kind":"done","id":"d","at":3}
```

Copy Codex response counters once from the provider's usage metadata. The adapter subtracts cached input and keeps reasoning within output. For another provider use `kind:"usage"` with `id` and normalized `uncached`, `cached`, `output` counts. Omit missing counters. Never infer usage from payload length.

Keep cross-ticket/shared work once with no ticket and use a separate project alias for unknown projects. Include known incomplete work with its ticket. Report projects and tickets by ordinal. Per-role completed counts overlap when multiple roles contributed. The project deduplicates completed tickets. Compare completed means alongside total deltas, unfinished and unassigned totals, failures and rework. Elapsed time spans first to last recorded event, including waits. Missing counters or times show as null. If a ticket has no usage event, `missingUsageTickets` counts it and token totals, means and comparison deltas covering that ticket stay null. Individual measured tickets remain visible. An explicit zero counts as observed. Use complete exports before drawing cost conclusions.

## Live verification

Use only authorized tools. Compare a cold scoped summary for each ticket against the same order with valid project versions. Compare a paged Triage snapshot with one unchanged incremental refresh. Count returned characters separately from model usage. For tool discovery measure only selected declarations, verify every parameter and restriction survives and count identical server guidance once. The host still controls its own injected text and completion messages.

## Status checks for known tickets

Use one scoped `task_list` with the exact keys and `fields: ["status_name"]` for up to 200 distinct keys in one archive state. The optional `ticketStatuses(read, project_id, keys, archived)` helper in the skill's `scripts/reads.mjs` takes a callback returning a single result body. It preserves the requested order and repeated keys, checks identifiers and revisions, and follows cursors. An incomplete result is an error. Verify the project and archive state before a fresh lookup. Read `task_context` for a claim or any decision that depends on current directions, blockers or evidence.

For a matched check, compare seven one-key calls with one seven-key call, using identical fields, permissions and ticket revisions. Alternate order over three pairs. In a 28 December 2026 Code Mode sample, median elapsed time fell from 1,314 ms to 170 ms. Serialized result bodies fell from 1,316 to 758 characters in total. All seven IDs, keys, revisions and statuses matched in requested order. Timing depends on the host and workload. This measures reads only, with no claim about provider billing.

## One coordinator burst

From the installed skill root, use `node scripts/plan.mjs` with JSON metadata on stdin for mixed work. The [coordinator instructions](../../skills/checklist/references/orchestration.md#one-plan-per-burst) give the input fields. Use the narrow tool directly for one simple question. A plan selects requests and groups notices. It cannot authorize delivery or suppress T3's own completion notifications.

A JavaScript host can import `coordinate(input, host)` from the skill's `scripts/coordinator.mjs`. Call it once for already available events under one verified session and grant generation. Supply the current `available` Checklist declarations and a `discover` callback to display selected schemas with identical guidance once. Supply `read(tool, args)` returning a scoped result body or throwing on a refusal (use `resultBody` for raw MCP replies). The host checks destinations and handles each `notice` group in priority order. Keep confirmations as they arrive, reconcile uncertain outcomes before retrying and keep acknowledgments separate. Use `completion(id)` only for an already finished delegation whose result is missing. These callbacks must not launch agents or poll. Pass a `snapshots` Map keyed by Triage ID for valid complete prior snapshots. Store only successful results from the same scope. Keep each returned context intact. The next same-scope action in this burst can reuse complete project blocks directly. Compaction, changed scope or a partial result requires fresh context. No state persists automatically between calls.

## Measure coordinator wakes

Record one `wake` for an observed coordinator turn caused by a wake. Use a project-unique, opaque alias in `id`. Carry that same alias as `wake_id` on every response for the turn. Keep project and ticket attribution consistent within a wake. Omit the ticket throughout for cross-ticket work. Host notices, messages, acknowledgments and tool calls alone do not prove a wake. Use actual provider counters from authorized metadata exports. Never estimate usage from character counts, or treat a missing export as zero.

```jsonl
{"project":"demo","ticket":"one","kind":"wake","id":"w1","role":"coordinator","at":10}
{"project":"demo","ticket":"one","kind":"codex","wake_id":"w1","role":"coordinator","response_id":"r1","at":11,"usage":{"input_tokens":210,"cached_input_tokens":180,"output_tokens":14}}
```

The report retains individual wake totals by ordinal, mean counters per wake, wake counts per completed ticket, missing usage and unlinked coordinator response counts. An unmeasured wake invalidates affected totals and means. Responses with no wake label remain in project accounting only for the relevant role and ticket. Report partial periods as partial. Billing and provider-side wake suppression are outside this integration.

## Contribution coverage

Attribute usage to the ticket, model and role. Supply the same stable `run_id` on each start and its usage when a contributor starts more than once. Missing or ambiguous measurements leave the affected totals and comparisons unknown. The report counts uncovered starts in `missingUsageRuns` and reports `partial: true` even with `--complete`. Project `observedUsage` contains only recorded subtotals and never enters comparisons. The frozen before sample has two unattributed worker starts, so its usage delta is intentionally unknown. Explicit zero remains a measurement. Keep observed values separate from estimates and keep delivery, wake, response and acknowledgment events distinct.
