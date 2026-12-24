---
name: checklist
description: Route Checklist MCP tickets, Triages, handoffs and reviews.
---

# Checklist

Cite `KEY "Title"`; discovered tools only; omit `command_id` on new writes; `project_resolve`; claim after `task_context`; non-contributor review; silence never frees claims; plain-English For You.

## Route ([all 11](references/routing.md))

| Need | Read | Write | Guide |
|---|---|---|---|
| Ticket, assigned | `task_context`, `my_work` | `work_claim` | [Start](references/quick-start.md), [Worker](references/worker-guide.md) |
| Resume, inbox | `work_resume`, `session_inbox` | `work_takeover`, `message_ack` | [Work](references/work.md) |
| Plan, overview, outcome | `triage_parallel_suggest`, `triage_overview`, `triage_outcome` | `triage_orchestrate` | [Coord](references/coordinator-guide.md), [Triage](references/coordinate.md) |
| Handoff, delegate | `work_handoff_prepare` | `work_handoff_offer`, `work_delegate` | [Handoffs](references/handoffs.md) |
| Submit, review | `work_submit_prepare`, `review_context` | `work_submit`, `work_claim` | [Reviewer](references/reviewer-guide.md), [Review](references/review.md) |

[Orch](references/orchestration.md), [Admin](references/administration.md), [Practices](references/recommended-practices.md), [Driven](references/driven-sessions.md), [Research](references/research.md), [Tools](references/tool-index.md), [Context](references/context-reuse.md), [Recovery](references/recovery.md), [Evidence](references/evidence-lookup.md)
