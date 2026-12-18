---
name: checklist
description: Coordinate tickets via Checklist MCP for Claude, Codex, and Gemini.
---

# Checklist

1. Cite `KEY "Title"`; tools accept UUIDs/keys (`NOT_FOUND` + `details.field`); discovered schemas only; omit `command_id` on new writes.
2. Workspace: `project_resolve` (no `workspace_path`); container: `project_create` + `project_workspace_bind`.
3. Claim after `task_context`; non-contributor review; silence never frees claims; `work_takeover` recovers; reports outside repo ([reports](references/reports.md)).
4. Triages (`docs/triage-orchestrators.md`): orchestrator owns Triage/messages; each thread claims its ticket/messages; add mid-pass tickets.

## Start

- [Quick start](references/quick-start.md) — discover, read, claim, checkpoint, note, submit, recover
- [Worker](references/worker-guide.md) ([work](references/work.md), [closeout](references/closeout.md)) | [Coordinator](references/coordinator-guide.md) ([coordinate](references/coordinate.md), [orchestrate](references/orchestration.md)) | [Reviewer](references/reviewer-guide.md) ([review](references/review.md))

## Reference

- [MCP](references/mcp-usage.md), [tool sets](references/tool-sets.md), [setup](references/setup.md), [admin](references/administration.md), [practices](references/recommended-practices.md)
- Optional: [deploy](references/deploy.md), [diagnose](references/diagnose.md), [driven & scratch](references/driven-sessions.md)
