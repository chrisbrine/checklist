# Tool sets

Each Checklist tool description starts with its set (CL-638). Search by set name to find the tools for your job.

- **Work**: routine ticket work. Read, claim, checkpoint, capture, submit, notes, attachments, owner requests and operations. Most turns need only these.
- **Coordination**: Triages, batches, assignment, transitions, completion, delegation and handoffs.
- **Review**: independent reviews, verdicts and findings.
- **Admin**: project settings, rules, taxonomy, storage, cleanup, backups, imports and media rounds.

The list is still the complete authorized catalog. A tool you lack a grant for is not listed, and calling it by name is refused.

`Needs agent_rule_changes (else CODE).` marks a command that the service refuses with CODE (`HUMAN_CHANNEL_REQUIRED`, `FORBIDDEN` or `POLICY_DENIED`) while the owner limits the project to app-only changes. Do not retry it; ask the owner. A `FORBIDDEN` from a marked command means this policy, not a missing grant.

Ignored compatibility fields (a read's `command_id`, an ignored `expected_revision`) are no longer listed. Old calls that send them still work. Do not add them to new calls.
