# Admin: media publish, suggestions, decisions and rework

Generated from maintained catalog (`Admin`, 10 tools). Back: [tool index](tool-index.md) · [lookup guide](tool-index-lookup.md).
Confirm live presence and schema via current discovery; omit `command_id` on new writes. Grants no authority.

| Tool | Required selectors | Purpose | Route |
| --- | --- | --- | --- |
| `media_decision_list` | `project_id`, `round_id` | Read the append-only owner decision stream of a round | [administration-media](administration-media.md) |
| `media_follow_up_record` | `project_id`, `expected_revision`, `items`, `manifest_digest`, `manifest_id`, `observed_context_token`, `round_id` | Record one follow-up for 1 to 200 current Changes requested | [administration-media](administration-media.md) |
| `media_rework_create` | `project_id`, `epic_id`, `expected_revision`, `items`, `manifest_digest`, `manifest_id`, `observed_context_token`, `preview_digest`, `round_id` | Create or reuse Draft rework tickets | [administration-media](administration-media.md) |
| `media_rework_preview` | `project_id`, `epic_id`, `items`, `round_id` | Read which Draft rework tickets media_rework_create | [administration-media](administration-media.md) |
| `media_round_delete` | `project_id`, `expected_revision`, `reason`, `round_id` | Permanently remove a closed, canceled or archived round | [administration-media](administration-media.md) |
| `media_round_deletion_get` | `project_id`, `round_id` | Read the content-free deletion summary of a deleted round | [administration-media](administration-media.md) |
| `media_round_finish` | `project_id`, `expected_revision`, `manifest_digest`, `manifest_id`, `observed_context_token`, `round_id` | Close an Open round from its exact manifest | [administration-media](administration-media.md) |
| `media_round_publish` | `project_id`, `expected_revision`, `items`, `observed_context_token`, `round_id` | Publish exact Draft targets of a round | [administration-media](administration-media.md) |
| `media_round_successor` | `project_id`, `expected_revision`, `items`, `manifest_digest`, `manifest_id`, `observed_context_token`, `source_round_id`, `title` | Create a Draft successor of an Open or closed round | [administration-media](administration-media.md) |
| `media_suggest` | `project_id`, `disposition`, `expected_revision`, `items`, `observed_context_token`, `round_id` | Append attributed suggestions | [administration-media](administration-media.md) |
