---
name: checklist
description: Coordinate tickets via Checklist MCP for Claude, Codex, and Gemini.
---

# Checklist

Active: Rust server (PostgreSQL, Garage S3), Mac (`apps/macos`), web (`apps/web`), host MCP brokers.

1. Cite `KEY "Title"`. Tools take UUIDs or keys (`NOT_FOUND` + `details.field`).
2. Providers: Claude, Codex, Gemini. Discovered schemas only; omit `command_id` on new writes.
3. Workspace: `project_resolve` (no `workspace_path`); container setup: `project_create` + `project_workspace_bind`.
4. Claim before edits; reviews exclude contributors; recover via `work_takeover`. Output outside repo ([reports](references/reports.md)); archive ticket-only threads on Done/Cancel.
5. Triages (`docs/triage-orchestrators.md`): the orchestrator holds the Triage and gets all of its messages; each thread claims its own ticket and gets that ticket's messages. An orchestrator adds a ticket that it creates during a pass.

## Read next

- [MCP](references/mcp-usage.md), [setup](references/setup.md), [deploy](references/deploy.md)
- [Work](references/work.md), [scope](references/start-work.md), [claims](references/claims.md), [submit](references/submission.md)
- [Messages](references/messages.md), [requests](references/requests.md), [review](references/review.md)
- [Coordinate](references/coordinate.md), [orchestrate](references/orchestration.md), [driven](references/driven-sessions.md)
- [Admin](references/administration.md), [practices](references/recommended-practices.md)
