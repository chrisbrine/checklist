# Running-server support, remaining commands

Part of [orchestration](orchestration.md).

| Discovered command | Supported use and boundary |
| --- | --- |
| `batch_release` | Holder releases a selected live subset with a reason; each ticket keeps its one Triage membership. Implementation returns to Queued; review returns its request to eligible pickup. |
| `batch_review_record` | Actual independent reviewer records every remaining live claim with per-ticket outcomes/gates. Reviewer-side `blocked` and a pass without Done keep membership; reject, `evidence_missing`, `not_run` and `blocked` with `blocked_on:"implementation"` move the ticket back to its return Triage while that Triage has an orchestrator, and the implementation-side returns give it to its implementing holder as Active; a pass that marks it Done removes it. Every verdict ends its claim. |
| `work_takeover` | Eligible caller replaces a live ticket holder with reason/history/notices and ordinary reservation/independence checks. Does not transfer Triage coordination, stop external writers or confer frozen shared-write permission. Reconcile the new attempt before using any prior batch continuation. |
| `message_send` | Ticket notes (`task_id`), Triage notes (`triage_id` and no `task_id`) and project notes with an exact eligible session recipient, optional Triage/Epic subject, with truthful deliveries. A default ticket note reaches the ticket holder and the Triage orchestrator; `audience=holder` or `audience=orchestrator` narrows ordinary notes only. No role-based orchestrator directory, shared-inbox ownership or guaranteed native wake. |

All three setups above are supported as explicit human-authorized session workflows using these tools. The CL-124 project-level registry is retired: each Triage's orchestrator receives the notes of its tickets (CL-125, CL-248), and the app's Triage view with combined messages is CL-126. A Triage note uses `message_send` with `triage_id` and no `task_id`; a project note with no ticket and no Triage needs an exact recipient. Checkout/build holds currently rely on scoped notes and explicit agreement, not a service-enforced round lease. Multi-holder dispatch is not provided by one batch; choose separate disjoint batches or parent-held helpers. Unsupported host launch/wake routes remain unavailable, rather than becoming implied requirements to introduce automation.
