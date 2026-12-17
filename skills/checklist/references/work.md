# Handle work

Read the scope and claim rules before starting. Use the other procedures as needed.

- [Confirm project and ticket scope](start-work.md)
- [Triage, claims and checkpoints](claims.md)
- [Human requests and answers](requests.md)
- [Submission, rework and recovery](submission.md)
- [Messages and queued writes](messages.md)
- [Actionable inbox, semantics, preview and replies](messages-workflow.md)

### Ticket output and evidence (required in every project)

Ticket output includes reports, logs, measurements, screenshots, recordings, generated images and test builds. Preserve owner and project files. Never paste base64 file contents into notes.

1. Keep output outside the project in a private session folder with one subfolder per ticket (for example `CL-12/`). Redirect tools there or move their output there at once. Follow [temporary checker reports](reports.md) for `attachment_add` with `report_text`, recovery after `SOURCE_PATH_OUTSIDE_SCOPE`, and short-lived transfer copies in approved output areas.
2. Attach each file that a hand-in, an acceptance item, a review verdict or an owner request cites with `attachment_add` as a managed copy (the default). Cite the attachment ID and SHA-256 in `acceptance_evidence`; a path alone is not evidence. Workers attach managed copies only, up to 500 MiB per file; worker `mode=external_reference` comes with CL-607. For a larger build, or an app bundle the review does not open, keep it in the workspace and attach a `report_text` with its path, size and SHA-256. Ask the owner (`human_request_create`) when the review needs its bytes.
3. Copy an image from a provider image folder (for example `~/.codex/generated_images/<thread>/`) into the ticket folder before you attach or use it.
4. After verifying the managed receipt and any required readback, move your temporary source to Trash (`/workspaces/.trash/` in containers, `~/.Trash` on macOS). Checklist now owns the managed copy, and its Done-evidence cleanup removes it under the project `ticket_cleanup` settings. Never delete managed files yourself, and never remove project or owner files.
5. When the ticket is Done or Canceled, move the rest of its ticket folder (files that no evidence cites) to Trash. Keep a file only while another open ticket cites it.

### Conversation cleanup when a ticket completes (required)

When a ticket becomes Done or Canceled, the orchestrator of its Triage (or, with no orchestrator, the session that recorded the final verdict or cancel) cleans up the provider conversations that served only that ticket. Do this before the session finishes its turn.

1. Select only conversations that were started for this ticket's work and serve no other open ticket or Triage: helper, check-runner, rework and reviewer conversations, `codex exec` threads and their subagent threads. Never select the owner's own conversations, a conversation the owner started, the orchestrator's own conversation while its Triage holds open tickets, or a conversation that holds another claim.
2. Make sure that its final report and cited evidence are attached to the ticket first.
3. Codex: run `codex archive <thread_id>`. A `codex exec` thread started only for a check, runner or review step may instead be deleted with `codex delete <thread_id>` after step 2.
4. Claude Desktop / T3 / Gemini: archive the ticket-only session through the host's supported session command (for example `archive_session` or `t3_thread_organize`) after moving any local token files to Trash.
5. Record one ticket note with each archived or deleted thread/session ID and the result. Report a failed or unavailable host command in that note; it never blocks Done.

For a short check or probe that needs no conversation record and makes no Checklist call, start Codex with `codex exec --ephemeral -o <ticket folder>/<name>.md`, so no session file stays. Do not use `--ephemeral` for implementation, review or any run that claims work, because claim recovery reads the session file.
