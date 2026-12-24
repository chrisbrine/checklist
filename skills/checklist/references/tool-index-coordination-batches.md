# Coordination: batches, bulk edits, transitions and completion

Generated from maintained catalog (`Coordination`, 17 tools). Back: [tool index](tool-index.md) · [lookup guide](tool-index-lookup.md).
Confirm live presence and schema via current discovery; omit `command_id` on new writes. Grants no authority.

| Tool | Required selectors | Purpose | Route |
| --- | --- | --- | --- |
| `batch_claim` | `project_id`, `batch_id`, `policy_revision` | Claim every member of a prepared batch atomically | [coordinate-batches](coordinate-batches.md) |
| `batch_complete_passing` | `project_id`, `batch_id` | Complete each accepted member of a batch independently | [coordinate-batches](coordinate-batches.md) |
| `batch_discard` | `project_id`, `batch_id`, `expected_revision`, `reason` | Discard a never-claimed preparation | [coordinate-batches](coordinate-batches.md) |
| `batch_get` | `project_id`, `batch_id` | Read one batch by batch_id | [coordinate-batches](coordinate-batches.md) |
| `batch_list` | `project_id` | List the project's batches, or one Triage's batches | [coordinate-batches](coordinate-batches.md) |
| `batch_prepare` | `project_id`, `expected_revision`, `phase`, `tasks`, `triage_id` | Freeze 1 to 200 current Triage members for one phase | [coordinate-batches](coordinate-batches.md) |
| `batch_release` | `project_id`, `batch_id`, `members`, `reason` | Release selected live claims of a batch atomically | [coordinate-batches](coordinate-batches.md) |
| `batch_retriage_remaining` | `project_id`, `batch_id` | Put a batch's failed, stale, unclaimed or otherwise remaining | [coordinate-batches](coordinate-batches.md) |
| `batch_submit` | `project_id`, `batch_id`, `members` | Submit every remaining live implementation claim of a batch | [coordinate-batches](coordinate-batches.md) |
| `release_set_complete` | `project_id`, `release_set` | Complete every ticket held for one release_set | [coordinate-triages](coordinate-triages.md) |
| `review_request` | `project_id`, `expected_revision`, `gate`, `target_manifest_id`, `task_id` | Queue an independent review of a ticket's current target | [review-route](review-route.md) |
| `task_archive` | `project_id`, `expected_revision`, `task_id` | Archive, unarchive, trash or restore one ticket | [administration](administration.md) |
| `task_bulk_edit` | `project_id`, `changes`, `tasks` | Preview or apply one change to up to 200 revision-checked | [administration](administration.md) |
| `task_bulk_undo` | `project_id`, `original_command_id`, `tasks` | Preview or apply the compensation of one bulk edit | [administration](administration.md) |
| `task_complete` | `project_id`, `current_manifest_id`, `expected_revision`, `task_id` | Mark a ticket Done when its current target and every pinned | [coordinate-triages](coordinate-triages.md) |
| `task_link` | `project_id`, `expected_revision`, `task_id` | Add or remove one same-project relation of a ticket | [administration](administration.md) |
| `task_transition` | `project_id`, `expected_revision`, `task_id` | Set one ticket's status | [administration](administration.md) |
