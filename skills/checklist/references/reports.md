# Attach a temporary checker report

Use your original enrolled checker session. Confirm the approved workspace,
project and exact ticket. Keep each report in a fresh private directory with a
ticket subfolder. For example, use `mktemp -d` and create `EX-12/` inside it.
Preserve the original bytes and compute their SHA-256 before uploading. Never
attach another worker's report as your own or put secrets into tool arguments.

## Managed text

After enrollment refresh tool discovery if needed. A cached catalog can predate
the session. A workspace-less fallback refuses file-backed uploads (`path`,
`workspace_file`, `attempt_evidence`, `external_reference`) with
`FILE_ACCESS_REQUIRED`, while `report_text` opens no local file and runs on any
verified live worker session with `attachment_add` write access. On
`FILE_ACCESS_REQUIRED`, keep the report and check binding in a fresh session.

If the native `attachment_add` description advertises `report_text`, supply your
own non-secret UTF-8 text directly. The broker opens no source file. This also
works after a definite `SOURCE_PATH_OUTSIDE_SCOPE` for your private path.
Keep the completed check. Omit `path`, `staged_upload` and `command_id` on the
new call. Use a plain filename. Here is a synthetic example with an exact hash.

```json
{
  "project_id": "example-project",
  "task_id": "example-ticket",
  "mode": "managed",
  "name": "installed-check.txt",
  "description": "Independent installed check of build example-123",
  "expected_sha256": "b730470a504637077a3a95c6cc7306c737b824c3d24cda6b525f1b99841ee3c1",
  "source": {"kind": "report_text", "text": "Installed check passed.\n"}
}
```

Use 1–65,536 UTF-8 bytes without NUL. Preserve line endings, including a final
newline. When preparing JSON from an existing report use the bytes decoded as
UTF-8 without newline conversion. `SOURCE_CHANGED` means check the bytes and
digest before proceeding. The original description must include the full build
ID for independent installed evidence. An edit later cannot add that proof.

## Older brokers, attempt evidence and large files

`work_claim`/`work_resume` advertise a host-local `evidence_workspace` (`evidence_dir` vs `scratch_dir` outside tracked sources). Stage files from `evidence_dir` via `attachment_add` with `source: {"kind": "attempt_evidence", ...}`; `scratch_dir` is refused (`SCRATCH_EVIDENCE_REFUSED`).

For authorized workspace files over 500 MiB, `attachment_add` supports `mode: "external_reference"` with zero `/tmp` copy and host-verified scope and SHA-256 (`managed` remains default). `attachment_read` re-verifies scope and on-disk hash/size, and retention never deletes external originals. On older brokers without `attempt_evidence` or `external_reference`, use a fresh private ticket subfolder in an approved ignored output area, verify the hash, and pass its workspace-relative `path` (no symlinks, hard links, or shared names; keep out of commits/captures).

## Verify before cleanup

- For `accepted`, call `operation_wait` until terminal. On uncertainty check the receipt/operation first; replay only the original command ID and identical input. Never start a second upload on an uncertain outcome.
- Verify the final attachment ID, project, ticket, author, length and SHA-256, keeping the receipt's `object_version`. For small reports call `attachment_read` (`representation: "original"`, `object_version`, `offset: 0`, exact `length`) and verify bytes, digest and EOF; release direct leases with `attachment_read_release` (container brokers close their own holds).
- On stale leases, changed targets, cleaned originals, 0-byte `transfer_unavailable`, or `ATTACHMENT_LEASE_MISMATCH`, preserve the report and follow `affected_selector` and `next_step` (`attachment_read` metadata or `attachment_list`); Checklist never substitutes preview bytes, and a read failure never justifies a second upload.
- Cite the ID and SHA-256. Only after confirmation move scratch and temporary copies to Trash (`/workspaces/.trash/` in containers, `~/.Trash` on macOS). Leave managed storage to Checklist.
