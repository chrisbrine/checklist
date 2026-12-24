# Admin: storage, cleanup, backups, diagnostics and imports

Generated from maintained catalog (`Admin`, 21 tools). Back: [tool index](tool-index.md) · [lookup guide](tool-index-lookup.md).
Confirm live presence and schema via current discovery; omit `command_id` on new writes. Grants no authority.

| Tool | Required selectors | Purpose | Route |
| --- | --- | --- | --- |
| `archive_storage_settings` | `project_id`, `archive_storage`, `expected_revision`, `settings_revision` | Set the project's archive storage | [administration](administration.md) |
| `attachment_cleanup_preview` | `project_id`, `task_id` | Preview the managed-file cleanup that archiving the ticket named | [administration](administration.md) |
| `attachment_missing_list` | `project_id` | List this project's absent managed originals | [administration](administration.md) |
| `attachment_missing_settle` | `project_id`, `attachment_id` | Record one confirmed missing managed original | [administration](administration.md) |
| `backup_create` | `project_id` | Create a verified full-store backup | [administration](administration.md) |
| `backup_incomplete_preview` | `project_id` | List indexed incomplete backups | [administration](administration.md) |
| `backup_incomplete_retire` | `project_id`, `preview_sha256` | Move the incomplete backups of an exact | [administration](administration.md) |
| `backup_retention_apply_answer` | `project_id`, `request_id`, `response_id` | Apply the backup retention rule from the owner's own answer | [administration](administration.md) |
| `backup_retention_status` | `project_id` | Read whether automatic backup retention applies and what | [administration](administration.md) |
| `cleanup_job_cancel` | `project_id`, `cleanup_job_id`, `expected_revision` | Cancel a cleanup job | [administration](administration.md) |
| `cleanup_job_get` | `project_id`, `cleanup_job_id` | Read one cleanup job by cleanup_job_id | [administration](administration.md) |
| `cleanup_job_list` | `project_id`, `task_id` | List the managed-file cleanup jobs of the ticket named | [administration](administration.md) |
| `cleanup_job_retry` | `project_id`, `cleanup_job_id`, `expected_revision` | Retry a failed cleanup job | [administration](administration.md) |
| `diagnostics_summary` | `project_id` | Read aggregate diagnostics for the selected project only | [diagnose](diagnose.md) |
| `import_commit` | `project_id`, `expected_revision`, `preview_digest`, `source_format`, `source_namespace`, `staged_upload` | Commit an import preview | [administration](administration.md) |
| `import_preview` | `project_id`, `source_format`, `source_namespace`, `staged_upload` | Preview importing a staged project document and return | [administration](administration.md) |
| `import_receipt_get` | `project_id`, `receipt_id` | Read one import receipt by receipt_id, including the revision | [administration](administration.md) |
| `import_rollback` | `project_id`, `expected_revision`, `receipt_id` | Roll back an import whose destination is unchanged | [administration](administration.md) |
| `storage_missing_list` | `project_id` | Check this project's required managed files | [administration](administration.md) |
| `storage_missing_settle` | `project_id`, `family`, `record_id`, `relative_path` | Record one confirmed absence | [administration](administration.md) |
| `ticket_cleanup_receipts` | `project_id` | Read bounded automatic cleanup summaries for this project | [administration](administration.md) |

Workspace brokers allow `path` instead of `staged_upload` on `import_preview` and `import_commit`.
