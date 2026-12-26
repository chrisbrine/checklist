# Handle work

- [Fleet council profiles, pinned rounds and reviewer reports](council.md)

Read the scope and claim rules before starting. Use the other procedures as needed.

- [Confirm project and ticket scope](start-work.md)
- [Triage, claims and checkpoints](claims.md)
- [Claim, review and push route](review-route.md)
- [Human requests and answers](requests.md)
- [Submission, rework and recovery](submission.md)
- [Messages and queued writes](messages.md)
- [Actionable inbox, semantics, preview and replies](messages-workflow.md)
- [External intake, checks and write-back](external-intake.md)
- [Ticket closeout and host cleanup](closeout.md)

### Ticket output and evidence (required in every project)

Ticket output includes reports, logs, measurements, screenshots, recordings, generated images and test builds. Preserve owner and project files. Never paste base64 file contents into notes.

1. Keep output outside the project in a private session folder or the host-local `evidence_workspace` (`evidence_dir` vs `scratch_dir`) advertised by `work_claim`/`work_resume`, with one subfolder per ticket (for example `CL-12/`). Stage `evidence_dir` files via `attachment_add` (`source.kind="attempt_evidence"`); `scratch_dir` is refused (`SCRATCH_EVIDENCE_REFUSED`), and `work_source_capture` emits non-blocking `ACCIDENTAL_TICKET_OUTPUT` warnings for tracked output. Follow [temporary checker reports](reports.md) for `report_text`, recovery after `SOURCE_PATH_OUTSIDE_SCOPE`, and transfer copies.
2. Attach each file that a hand-in, an acceptance item, a review verdict or an owner request cites with `attachment_add` as a managed copy (the default, up to 500 MiB per file). Cite the attachment ID and SHA-256 in `acceptance_evidence`; a path alone is not evidence. Interrupted managed uploads expose `attachment_recovery` on `command_status` (replaying the original `command_id` resumes from `staged_upload` across broker restart), and commit refusals return `upload_reconciliation` (`transfer_state`, `next_step`). For authorized workspace files over 500 MiB (such as large builds), use `mode: "external_reference"` (zero `/tmp` copy; host-verified scope and SHA-256 on add and `attachment_read`; retention never deletes external originals) or attach a `report_text` with path, size and SHA-256 when bytes are not needed. Ask the owner (`human_request_create`) when an external file is outside workspace scope.
3. Copy an image from a provider image folder (for example `~/.codex/generated_images/<thread>/`) into the ticket folder before you attach or use it.
4. After verifying managed receipts, retire temporary local sources and closed ticket folders to Trash following [ticket closeout and host cleanup](closeout.md).

### Conversation cleanup when a ticket completes (required)

When a ticket becomes Done or Canceled, Checklist returns a compact `closeout` summary of outstanding evidence receipts, remaining notices, verified ticket-only sessions, uncertain sessions, and supported actions (`automatic_host_deletion: false`). Follow [ticket closeout and host cleanup](closeout.md) to retire local ticket folders to Trash, archive verified ticket-only conversations (excluding owner, orchestrator, and live-claim sessions), and record the step result via `message_send`. A failed host archive never undoes a valid verdict or implies a native process stopped.
