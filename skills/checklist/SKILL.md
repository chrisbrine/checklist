---
name: checklist
description: Coordinate tickets via Checklist MCP tools (claims, captures, notes, attachments, triages, reviews) for Claude, Codex, and Gemini.
---

# Checklist

1. Cite items as `KEY "Title"`. Tools accept UUIDs or keys (`HEIR-835`, `HEIR-E20`); bad keys return `NOT_FOUND` + `details.field`.
2. Providers: Claude, Codex, Gemini (Antigravity). Use only discovered schemas.
3. Omit `command_id` on new MCP writes; reuse an ID only for unknown-outcome retries.
4. Claim before editing; reviews exclude contributors. Recover stale claims via `work_takeover`.
5. Keep output outside the repo. [Attach reports](references/reports.md). Archive ticket-only threads on Done/Cancel.

## Read next

- [MCP usage](references/mcp-usage.md) and [setup](references/setup.md)
- [Work and cleanup](references/work.md), [scope](references/start-work.md) and [claims](references/claims.md)
- [Messages](references/messages.md) and [human requests](references/requests.md)
- [Submission](references/submission.md) and [review](references/review.md)
- [Coordination](references/coordinate.md), [orchestration](references/orchestration.md) and [driven sessions](references/driven-sessions.md)
- [Administration](references/administration.md) and [recommended practices](references/recommended-practices.md)
- [Full workflow](../../docs/agents/checklist-workflow.md)
