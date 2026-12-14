# Helper hand-ins and operation reads

Part of [driven sessions](driven-sessions.md).

## Helper hand-ins and call limits

This section applies on every host, to each helper: a subagent or a provider run such as `codex exec`.

- A call-limited helper writes its hand-in skeleton first (`notes.md`, `files.json`) and updates it after each milestone. A helper that stops at its limit then still leaves a usable hand-in.
- The orchestrator gives a call-limited helper a package small enough for its limit. Name the limit in the brief, and tell the helper at which call to finish the hand-in. Split a package that does not fit.
- The orchestrator packages a stopped helper's work from its report and its files. Check the bytes, write the missing hand-in parts and record that the orchestrator wrote them. The stopped helper stays a contributor.
- A resumed helper can keep the same limit. Put remaining work in a fresh continuation helper, and give it the earlier report.
- A helper can start its own subagents for independent parts. It stays responsible for its hand-in, and it names each subagent there, because each one is an implementation contributor.

Two Claude subagents with a 50-call limit stopped before they wrote their hand-ins in Pass 9 of the Checklist project.

## Reads that run as operations

A check of operation scheduling needs a call that really becomes an operation. The reply then has `command_outcome:"accepted"` and an `operation_id`; read the result with `operation_get`, in `result.data` (or `operation_wait`). A synchronous reply observes no operation scheduling, so that check item is not shown (repo contract: `docs/mcp-contract.md`, Long command operations CL-353).

| Read | Route | When and who |
| --- | --- | --- |
| `attachment_read` | input | Each call with `representation` `preview` or `original`. The default `metadata` stays synchronous. Use this read first: it needs only an existing attachment. |
| `attachment_cleanup_preview` | always | Agent call with the task. |
| `backup_prune_preview` | always | Owner channel only: an agent cannot call it. |
| `backup_incomplete_preview` | always | List incomplete/staging backup folders and exact keep reasons. Apply only the final preview digest through `backup_incomplete_retire`. |
| `import_preview` | always | Agent call with an authorized source. |
| `policy_preview` | always | Agent call with a policy. Legacy Swift service only: the Rust server returns impact and digest inline, with no `operation_id`, so this read observes no operation scheduling there. |
| `restore_preview` | always | Owner channel only. An agent gets `STORAGE_BOUNDARY_REQUIRED`. |
| `media_publication_preview` | always | Owner channel only. |
| `task_get` | input | Only with the owner-only `include_completion_eligibility: true` and file-backed or source-backed evidence. An agent cannot use this route. |
| `review_context` | input | Only when the call names an artifact, attachment or source capture, or when the selected current manifest needs source, artifact or Playtest verification. A ticket with no such review target stays synchronous. |
| `review_prepare` | input | The same condition as `review_context`. |
| `review_batch_inputs` | input | The same condition as `review_context`. |

The table follows the contract route lists (`docs/mcp-contract.md`), which describe the retained legacy Swift local service (retired at cutover 10B). A row names any deployed Rust server difference. `scripts/skill_references.py` and `scripts/validate-plan.py` compare the methods and routes of this table with the contract.
