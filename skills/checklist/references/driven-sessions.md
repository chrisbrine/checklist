# Sessions that another agent starts (optional)

Read this only when an orchestrator starts a provider session outside that provider's own desktop or terminal host, for example `codex exec` started from a Claude conversation or a script. A native Codex or Claude conversation, including a Triage that Codex itself orchestrates, uses its MCP connection; it needs only [helper hand-ins and call limits](driven-helpers.md), [reads that run as operations](driven-helpers.md#reads-that-run-as-operations) and the [brief templates](driven-briefs.md) from this reference. A native Codex or Claude orchestrator uses the brief templates for every helper session that it starts, on any host.

Each host has its own section. A host without a section here is not supported for this route until someone observes and records it.

## Parts

- Every host: [helper hand-ins and operation reads](driven-helpers.md).
- Codex CLI: [procedure](driven-codex-exec.md), [lifetime, identity and stage scope](driven-codex-exec-identity.md), [running-thread notes](driven-exec-notes.md) and [their delivery](driven-exec-notes-delivery.md).
- Codex app: [native app notes](driven-app-notes.md) and [relay text](driven-app-notes-relay.md).
- Scratch, in order: [scratch cleanup and cache settings](driven-scratch.md), [markers and scope](driven-scratch-markers.md), [ticket binding](driven-scratch-tickets.md), [preview and apply](driven-scratch-apply.md), [containers](driven-scratch-containers.md), [recovery](driven-scratch-recovery.md), [Trash final gate](driven-scratch-trash.md), [qualification runs](driven-scratch-qualification.md) and [retention and cache settings](driven-scratch-cache.md).
- Briefs: [Triage pre-step and implementer](driven-briefs.md), [reviewer](driven-brief-reviewer.md) and [its verdict steps](driven-brief-reviewer-verdicts.md), [check runner](driven-brief-check-runner.md), [its checks](driven-brief-check-runner-checks.md) and [its finish](driven-brief-check-runner-finish.md), and [rework](driven-brief-rework.md).
- [Other hosts](driven-other-hosts.md).

## Kept anchors

Older links use these anchors.

### Helper hand-ins and call limits

See [helper hand-ins and call limits](driven-helpers.md#helper-hand-ins-and-call-limits).

### Reads that run as operations

See [reads that run as operations](driven-helpers.md#reads-that-run-as-operations).

### Codex CLI (`codex exec`)

See [Codex CLI](driven-codex-exec.md).

### Scratch cleanup and cache settings

See [scratch cleanup and cache settings](driven-scratch.md).

### Reviewer brief template

See [reviewer brief template](driven-brief-reviewer.md).
