# Media review types, rounds and publication

Part of [administration](administration.md).

An agent sets up Media review through the MCP when asked; the owner need not add a type in the app (CL-419). Each command requires `agent_rule_changes=allowed` and records the agent as the actor. Omit `command_id` on writes.

- Built-in starter: `media_type_adopt_starter` with `starter` (exact ID or name: `generic`, `text`, `animation`, `video`, `animation_video` "Animation takes", `audio`) and `expected_revision` (the project revision).
- Custom type: `media_type_create`, then `media_type_adopt` with the result's `draft_revision_id` and `observed_type_token`. Change it with `media_type_revise`, then adopt again. Retire it with `media_type_retire`.
- Restore a retired type with `media_type_restore` (CL-420).
- Publication: read `media_round_get` and send each item's `publication_preview` target and basis to `media_round_publish`.
- Rounds (CL-420): cancel with `media_round_cancel` and a reason, archive a closed or canceled round with `media_round_archive`, close an Open round with `media_round_finish` and the `manifest` fence from `media_round_get`, and start a successor with `media_round_successor`.
- Rework (CL-420): read `media_rework_preview` for exact Changes requested items and an Epic, then send its fences, items and `preview_digest` to `media_rework_create`.
- Owner-only media actions: the owner keeps media decisions (`media_decide`, suggestion adoption, bulk decisions) and context approval/reconciliation (`docs/mcp-contract.md`, CL-419, CL-420).

## Prepare a round that the owner can decide (CL-826)

1. Look at each take first: play it or read its frames in order.
2. Add the comparison piece. When an earlier version of the same take exists, put it in the type's comparison slot: `reference` in `animation_video` ("Earlier take"), `video` and `audio`. The types `generic`, `text` and `animation` have none. Without an earlier version, leave the slot empty: never use another take or the same file.
   - In `media_intake_preview`, give both files the same `columns`: `group`, `title` and the metadata. Only `slot` differs: `take` for the new file, `reference` for the earlier one. With another title, the earlier file can name the item.
   - Map every metadata column, or the rows stay unresolved (`MEDIA_MAPPING_REQUIRED`): `"mapping":{"input":"selected_files","assignments":[{"field_id":"character","source":{"kind":"column","column_id":"character"}}]}`, with one such assignment for each field. `group`, `slot` and `title` need none.
   - Correct a plan with `media_intake_revise`, not a new preview: a plan that stays unconfirmed blocks the whole round (`MEDIA_PLAN_REQUIRED`). Name each unresolved row in `resolutions` with `"disposition":"include"`; the mapping alone does not include it.
   - Then `media_intake_confirm` and `media_intake_capture`.
   - Several pictures to pick one from are one item (CL-876): files with the same `group`, `title`, `slot` and metadata become its candidates. Add the approved picture once in the reference slot. File names: two or more plain words, all different (`Painted theater.png`).
   - Create the round when its files are ready: the owner sees an empty Draft at once.
3. Record one honest suggestion for each item with `media_suggest`, on the Draft before you publish. Use the item's own `target_id`, `review_basis_signature` and `expected_revision` from `media_round_get`. Send one call per item, because a call has one `note`. The note gives a short reason from what you saw.
   - No fault: `accepted` with `winner_id`, also with one take.
   - A fault: `changes_requested` (with several takes also `none_fit: true`), or `needs_look` when you are not sure.
4. Publish. A changed file, title, metadata, review type or project context makes a Draft suggestion out of date. Read `media_round_get` again: where an item's `agent_suggestions` lacks yours, look again and suggest again.

A suggestion is never a decision: the item stays Pending until the owner answers. Only the owner adopts one (`media_adopt_suggestion`).
