# Attach a temporary checker report

Use your original enrolled checker session. Confirm the approved workspace,
project and exact ticket. Keep each report in a fresh private directory with a
ticket subfolder. For example, use `mktemp -d` and create `EX-12/` inside it.
Preserve the original bytes and compute their SHA-256 before uploading. Never
attach another worker's report as your own or put secrets into tool arguments.

## Managed text

After enrollment refresh tool discovery if needed. A cached catalog can predate
the session. A workspace-less fallback has no file stager. If you receive
`FILE_ACCESS_REQUIRED`, retain the report and check the binding in your
original session.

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

## Older brokers, larger reports and binary output

A private temporary path is outside the workspace grant. If the project permits
a transfer copy, create a fresh private directory in its approved, ignored
output area and a ticket subfolder. Copy only your own regular file there,
verify its original hash and use that copy's workspace-relative `path` with
the same name, description, managed mode and expected digest. Omit `source`.
Never use a symlink, hard link, another project's folder or a shared filename.
Keep the copy out of commits and source captures. If no route is authorized,
keep the original and report the refusal.

## Verify before cleanup

- For `accepted`, call `operation_wait` with the same project and operation ID
  until terminal. For uncertainty check the receipt and operation first.
  Replay only the original command ID and identical input. Never start a
  second upload on an uncertain outcome.
- Verify the final attachment ID, project, ticket, author, length and SHA-256.
  Retain the original object version from the upload receipt. Some lists omit
  it. For a small report use `attachment_read` with `representation: "original"`,
  that `object_version`, `offset: 0` and the exact byte count as `length`.
  Verify the bytes, digest and EOF. Release direct leases with
  `attachment_read_release`. Container brokers close their own holds.
- On a refusal such as `ATTACHMENT_LEASE_MISMATCH`, preserve the report and
  report the code. Check the version and range before another read. A read
  failure does not justify another upload.
- Cite the ID and SHA-256. Only after confirmation move your scratch and
  temporary transfer copies to Trash (`/workspaces/.trash/` in containers,
  `~/.Trash` on macOS). Leave managed storage to Checklist.
