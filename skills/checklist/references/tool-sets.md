# Tool sets

Each Checklist tool description starts with its set (CL-638). Search by set name to find the tools for your job.

- **Work**: routine ticket work. Read, claim, checkpoint, capture, submit (`work_submit_prepare`, `work_validate`), notes, attachments, owner requests and operations. Most turns need only these.
- **Coordination**: Triages, batches, assignment, transitions, completion, delegation and handoffs.
- **Review**: independent reviews, assessment templates (`review_prepare_assessment`), verdicts and findings.
- **Admin**: project settings, rules, taxonomy, storage, cleanup, backups, imports and media rounds.

The list is still the complete authorized catalog. A tool you lack a grant for is not listed, and calling it by name is refused.

`Needs agent_rule_changes (else CODE).` marks a command that the service refuses with CODE (`HUMAN_CHANNEL_REQUIRED`, `FORBIDDEN` or `POLICY_DENIED`) while the owner limits the project to app-only changes. The bulk commands refuse only archive rows and show the code on each row. Do not retry; ask the owner. A `FORBIDDEN` from a marked command can also be a revoked grant, which removes the tool from the next list.

Ignored compatibility fields (a read's `command_id`, an ignored `expected_revision`) are no longer listed. Old calls that send them still work. Do not add them to new calls.

If `service_info` shows `tool_catalog.current: false`, your tool declarations are older than the catalog (`changed_tools` names them). Start a new conversation to load the current ones; calls still work meanwhile.
