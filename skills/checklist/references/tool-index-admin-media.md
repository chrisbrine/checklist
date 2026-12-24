# Admin: media types, rounds and intake

Generated from maintained catalog (`Admin`, 20 tools). Back: [tool index](tool-index.md) · [lookup guide](tool-index-lookup.md).
Confirm live presence and schema via current discovery; omit `command_id` on new writes. Grants no authority.

| Tool | Required selectors | Purpose | Route |
| --- | --- | --- | --- |
| `media_intake_capture` | `project_id`, `expected_revision`, `intake_id`, `plan_id`, `row_ids` | Capture 1 to 200 original row_ids of a confirmed intake plan | [administration-media](administration-media.md) |
| `media_intake_confirm` | `project_id`, `expected_revision`, `intake_id`, `plan_digest`, `plan_id` | Confirm a Draft intake's exact plan | [administration-media](administration-media.md) |
| `media_intake_get` | `project_id`, `intake_id` | Read an intake: its immutable plan, original row IDs | [administration-media](administration-media.md) |
| `media_intake_preview` | `project_id`, `round_id` | Prepare a frozen intake plan for a Draft round | [administration-media](administration-media.md) |
| `media_intake_revise` | `project_id`, `expected_revision`, `intake_id` | Revise only uncaptured Draft intake rows | [administration-media](administration-media.md) |
| `media_item_link_task` | `project_id`, `expected_revision`, `item_id`, `round_id`, `task_id` | Set or clear one item's own ticket in a Draft or Open round | [administration-media](administration-media.md) |
| `media_round_archive` | `project_id`, `expected_revision`, `round_id` | Archive a closed or canceled round | [administration-media](administration-media.md) |
| `media_round_cancel` | `project_id`, `expected_revision`, `reason`, `round_id` | Cancel a Draft or Open round | [administration-media](administration-media.md) |
| `media_round_create` | `project_id`, `title`, `type_id` | Create a Draft media round | [administration-media](administration-media.md) |
| `media_round_get` | `project_id`, `round_id` | Read a page of one media round | [administration-media](administration-media.md) |
| `media_round_link_task` | `project_id`, `expected_revision`, `round_id`, `task_id` | Set or clear the fallback ticket of a Draft or Open round | [administration-media](administration-media.md) |
| `media_round_list` | `project_id` | List this project's existing media rounds oldest first | [administration-media](administration-media.md) |
| `media_type_adopt` | `project_id`, `expected_revision`, `observed_type_token`, `type_id`, `type_revision_id` | Adopt a type's exact Draft revision | [administration-media](administration-media.md) |
| `media_type_adopt_starter` | `project_id`, `expected_revision`, `starter` | Adopt one built-in starter type by ID or name | [administration-media](administration-media.md) |
| `media_type_create` | `project_id`, `title` | Create a Draft custom media type | [administration-media](administration-media.md) |
| `media_type_get` | `project_id`, `type_id` | Read one adopted, enabled media type | [administration-media](administration-media.md) |
| `media_type_list` | `project_id` | List this project's adopted, enabled media types | [administration-media](administration-media.md) |
| `media_type_restore` | `project_id`, `expected_revision`, `type_id` | Restore a retired media type to its adopted revision | [administration-media](administration-media.md) |
| `media_type_retire` | `project_id`, `expected_revision`, `type_id` | Retire a media type | [administration-media](administration-media.md) |
| `media_type_revise` | `project_id`, `expected_revision`, `type_id` | Add a new Draft revision to a media type at expected_revision | [administration-media](administration-media.md) |
