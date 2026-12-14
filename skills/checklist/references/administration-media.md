# Media review types, rounds and publication

Part of [administration](administration.md).

An agent sets up Media review for a project through the MCP when asked; the owner need not add a type in the app (CL-419). Each command requires the project's `agent_rule_changes` to be `allowed` and records the agent as the actor. Omit `command_id` on new MCP writes.

- Built-in starter: `media_type_adopt_starter` with `starter` (exact ID or name: `generic`, `text`, `animation`, `video`, `animation_video` "Animation takes", `audio`) and `expected_revision` (the project revision).
- Custom type: `media_type_create`, then `media_type_adopt` with the result's `draft_revision_id` and `observed_type_token`. Change it with `media_type_revise`, then adopt again. Retire it with `media_type_retire`.
- Restore a retired type with `media_type_restore` (CL-420).
- Publication: read `media_round_get` and send each item's `publication_preview` target and basis to `media_round_publish`.
- Rounds (CL-420): cancel with `media_round_cancel` and a reason, archive a closed or canceled round with `media_round_archive`, close an Open round with `media_round_finish` and the `manifest` fence from `media_round_get`, and start a successor with `media_round_successor`.
- Rework (CL-420): read `media_rework_preview` for exact Changes requested items and an Epic, then send its fences, items and `preview_digest` to `media_rework_create`.
- Suggestions: record your view with `media_suggest`. Only the owner adopts a suggestion (`media_adopt_suggestion` writes the item's decision).
- Owner-only media actions: the owner keeps media decisions (`media_decide`, suggestion adoption, bulk decisions) and context approval/reconciliation because these are the owner's own answers and approvals (Checklist repo contract: `docs/mcp-contract.md`, CL-419 and CL-420).
