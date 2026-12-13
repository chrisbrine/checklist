# Running-server support checked 22 October 2026

Part of [orchestration](orchestration.md). Next: [remaining commands](orchestration-support-commands.md).

The installed CLI catalog was read from the registered Checklist project folder, and these schemas were compared with `Catalog.swift`, `Groups.swift`, `Batches.swift`, `WorkAuthority.swift`, `TriageTransitions.swift` and `Communication.swift`. This was read-only inspection, not a new mutation or native-route qualification. The rows state the CL-125 membership and CL-248 routing rules of the [Triage orchestrator contract](../../../docs/triage-orchestrators.md) as installed in build 219 (27 October 2026); the older fixed-phase and ticket-only note behaviour of the 22 October build is superseded history. Re-discover on the installation used for a pass; some schemas leave nested member constraints to server validation.

| Discovered command | Supported use and boundary |
| --- | --- |
| `triage_create` | Creates a Triage, which is a plan until an orchestrator starts it; does not launch/assign workers. |
| `triage_orchestrate` | `start`, `checkpoint`, `finish`, reasoned `takeover` and verified same-conversation `resume`; identity comes from the caller. One current coordinator per Triage; no participant group or cross-Triage responsibility registry. |
| `triage_transition` | Exact group revision and per-member revisions; one status for every current member, all or none. Cannot enter Active or Review without their work workflows. Ordinary transitions retain memberships; Done or cancel removes those members; completion still needs exact gates. No worker dispatch. |
| `group_membership` | Revision-checked adds/removes. A ticket in any status, In progress included, can be added; the add follows the one-Triage-per-ticket and orchestrator rules, and an old `phase` input is ignored (a Triage has no phase). Later edits do not rewrite frozen batches or transfer claims. |
| `batch_prepare` | Freezes selected current members, phase, scopes, revisions/policy and review targets; rehearses claim guards without acquiring claims. |
| `batch_claim` | Claims the complete frozen selection for the actual caller; requires the preparation's positive `policy_revision`. Retains membership. No multi-recipient dispatch or token sharing. |
| `batch_submit` | Actual holder submits every remaining live implementation claim with its own evidence; atomic validation. Submission keeps each member in its implementing Triage and records that Triage as its return Triage. |
