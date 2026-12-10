---
name: checklist
description: Coordinate tickets via Checklist MCP tools (claims, captures, notes, attachments, triages, reviews) for Claude, Codex, and Gemini.
---

# Checklist

1. Cite items as `KEY "Title"`. Tools accept UUIDs or keys (`HEIR-835`, `HEIR-E20`); bad keys return `NOT_FOUND` + `details.field`.
2. Providers: Claude, Codex, Gemini (Antigravity). Use only discovered schemas.
3. Omit `command_id` on new MCP writes; reuse an ID only for unknown-outcome retries.
4. Claim before editing; reviews exclude contributors. Recover stale claims via `work_takeover`.
5. Write ticket output outside the repo, attach cited files, and archive ticket-only threads on Done/Cancel.

## Read next

- [mcp-usage.md](references/mcp-usage.md): `work_submit`, `EVIDENCE_STALE`, `review_context`, `work_takeover`, keys, Nalgrove changes.
- [setup.md](references/setup.md): setup, connection.
- [work.md](references/work.md): claims, checkpoints, notes, evidence, requests.
- [review.md](references/review.md): review, verdicts.
- [coordinate.md](references/coordinate.md): grouping, routing, policies.
- [orchestration.md](references/orchestration.md): Triage orchestration.
- [administration.md](references/administration.md): rules, statuses, tags, archive.
- [recommended-practices.md](references/recommended-practices.md): practices.
- [driven-sessions.md](references/driven-sessions.md): driven sessions.
- [checklist-workflow.md](../../docs/agents/checklist-workflow.md): full invariants.
