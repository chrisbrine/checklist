---
name: checklist
description: Coordinate tickets via Checklist MCP for Claude, Codex, and Gemini.
---

# Checklist

1. Cite `KEY "Title"`. Tools take UUIDs/keys (`NOT_FOUND` + `details.field`); discovered schemas only; omit `command_id` on new writes.
2. Workspace: `project_resolve` (no `workspace_path`); container: `project_create` + `project_workspace_bind`.
3. Claim before edits; reviews exclude contributors; silence never releases a claim; recover via `work_takeover`; output outside repo ([reports](references/reports.md)).
4. Triages (`docs/triage-orchestrators.md`): the orchestrator holds the Triage and gets all of its messages; each thread claims its own ticket and gets that ticket's messages. An orchestrator adds a ticket that it creates during a pass.

## Start here

- [Quick start](references/quick-start.md) — discover, read, claim, checkpoint, note, submit, recover
- [Worker](references/worker-guide.md) ([work](references/work.md)) | [Coordinator](references/coordinator-guide.md) ([coordinate](references/coordinate.md), [orchestrate](references/orchestration.md)) | [Reviewer](references/reviewer-guide.md) ([review](references/review.md))

## Reference

- [MCP](references/mcp-usage.md), [tool sets](references/tool-sets.md), [setup](references/setup.md), [admin](references/administration.md), [practices](references/recommended-practices.md)
- Optional (deploy, scratch, past hosts): [deploy](references/deploy.md), [driven & scratch](references/driven-sessions.md)
