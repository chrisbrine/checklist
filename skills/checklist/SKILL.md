---
name: checklist
description: Coordinate tickets via Checklist MCP for Claude, Codex, and Gemini.
---

# Checklist

1. Cite `KEY "Title"`. Tools take UUIDs/keys (`NOT_FOUND` + `details.field`); discovered schemas only; omit `command_id` on new writes.
2. Workspace: `project_resolve` (no `workspace_path`); container: `project_create` + `project_workspace_bind`.
3. Claim right after `task_context`; reviews exclude contributors; silence never releases a claim; recover: `work_takeover`; output outside repo ([reports](references/reports.md)).
4. Triages (`docs/triage-orchestrators.md`): orchestrator holds the Triage and gets its messages; each thread claims its ticket and gets its messages. Add tickets made mid-pass.

## Start here

- [Quick start](references/quick-start.md) — discover, read, claim, checkpoint, note, submit, recover
- [Worker](references/worker-guide.md) ([work](references/work.md), [closeout](references/closeout.md)) | [Coordinator](references/coordinator-guide.md) ([coordinate](references/coordinate.md), [orchestrate](references/orchestration.md)) | [Reviewer](references/reviewer-guide.md) ([review](references/review.md))

## Reference

- [MCP](references/mcp-usage.md), [tool sets](references/tool-sets.md), [setup](references/setup.md), [admin](references/administration.md), [practices](references/recommended-practices.md)
- Optional: [deploy](references/deploy.md), [diagnose](references/diagnose.md), [driven & scratch](references/driven-sessions.md)
