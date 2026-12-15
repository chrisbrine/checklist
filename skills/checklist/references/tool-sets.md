# Tool sets

Each Checklist tool description starts with its set (CL-638). Search by set name to find the tools for your job.

- **Work**: routine ticket work. Read, claim, checkpoint, capture, submit, notes, attachments, owner requests and operations. Most turns need only these.
- **Coordination**: Triages, batches, assignment, transitions, completion, delegation and handoffs.
- **Review**: independent reviews, verdicts and findings.
- **Admin**: project settings, rules, taxonomy, storage, cleanup, backups, imports and media rounds.

The list is still the complete authorized catalog. A tool you lack a grant for is not listed, and calling it by name returns `FORBIDDEN`.

`Needs agent_rule_changes.` marks a command that works only while the owner allows agent rule changes. Otherwise it returns `HUMAN_CHANNEL_REQUIRED`.

Ignored compatibility fields (a read's `command_id`, an ignored `expected_revision`) are no longer listed. Old calls that send them still work. Do not add them to new calls.
