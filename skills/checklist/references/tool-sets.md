# Tool sets

Each Checklist tool description starts with its set (CL-638). Select names first, then open just the schemas you need. Start with `project_resolve`. A worker usually needs `task_context` and `work_claim`, a coordinator `triage_overview` and a reviewer `review_context` and `work_claim`. Check each live schema before calling.

In Codex Code Mode filter ALL_TOOLS by exact name. Return the shared Checklist paragraph once, preserving every tool-specific description, refusal, argument and constraint. Example for a worker after resolving the project:

```js
const wanted = new Set(["mcp__checklist__task_context", "mcp__checklist__work_claim"])
const seen = new Set()
for (const tool of ALL_TOOLS.filter(t => wanted.has(t.name))) {
  text(tool.description.split("\n\n").filter(p => {
    if (!p.startsWith("Checklist coordinates project-scoped tickets,")) return true
    if (seen.has(p)) return false
    seen.add(p)
    return true
  }).join("\n\n"))
}
```

The host may repeat server instructions on each declaration. Keep any differing text. With limited search use `service_info.tool_index` or the installed tool index to locate names. Open only matching live declarations. Missing tools stay unavailable.

- **Work**: routine ticket work. Read, claim, checkpoint, capture, submit (`work_submit_prepare`, `work_validate`), notes, attachments, owner requests and operations. Most turns need only these.
- **Coordination**: Triages, batches, assignment, transitions, completion, delegation and handoffs.
- **Review**: independent reviews, assessment templates (`review_prepare_assessment`), verdicts and findings.
- **Admin**: project settings, rules, taxonomy, storage, cleanup, backups, imports and media rounds.

The list is still the complete authorized catalog. A tool you lack a grant for is not listed, and calling it by name is refused.

`Needs agent_rule_changes (else CODE).` marks a command that the service refuses with CODE (`HUMAN_CHANNEL_REQUIRED`, `FORBIDDEN` or `POLICY_DENIED`) while the owner limits the project to app-only changes. The bulk commands refuse only archive rows and show the code on each row. Do not retry; ask the owner. A `FORBIDDEN` from a marked command can also be a revoked grant, which removes the tool from the next list.

Ignored compatibility fields (a read's `command_id`, an ignored `expected_revision`) are no longer listed. Old calls that send them still work. Do not add them to new calls.

If `service_info` shows `tool_catalog.current: false`, your tool declarations are older than the catalog (`changed_tools` names them). Start a new conversation to load the current ones; calls still work meanwhile.
