# Hand over and resume

Part of [orchestration](orchestration.md).

Before a thread stops, checkpoint the remaining tickets, claims/attempt IDs (never tokens), helper identities and writer state, exact source/build, held paths, evidence, message/ack receipts, pending owner requests, waiters and next actions. The successor must explicitly accept coordination: finish/start when the original can finish, or use reasoned `triage_orchestrate action=takeover` from another eligible conversation. That transfers coordination only. Transfer/release ticket authority separately through the supported handoff, `batch_release` or reasoned `work_takeover`, and inspect resulting claims and batch membership before continuing. Takeover does not stop an external writer; reconcile its actual process/file state before another writer starts.

A queued note does not resume an idle host subagent. The orchestrator uses the supported host resume operation for an already authorized idle child (in Codex, `collaboration.followup_task`) and points it to the original note. A finished `codex exec` run instead needs a fresh authorized session and ordinary authority reconciliation. Silence, a timeout or a finished turn proves neither abandonment nor native closure. If a host cannot supply required closure evidence, retain the unknown state and report the capability limit. See [bounded work authority](../../../docs/work-authority.md).

An orchestrator that ends its turn while side sessions work keeps its own bounded, read-only wake watcher of member ticket status and named report files, and restarts it after each wake while work stays open; see [coordination](coordinate-wakes.md). The watcher is not a schedule, hidden runtime or model polling.
