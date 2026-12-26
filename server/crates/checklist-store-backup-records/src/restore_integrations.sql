-- CL-744: Pause active external integration links and fail in-flight check runs on restore
-- (docs/external-integrations.md §2.3). Pending outbox rows stay held until owner confirmation.
UPDATE checklist.integration_links
SET state='paused_restore', last_error_code='paused_after_restore',
    revision=revision+1, updated_at=clock_timestamp()
WHERE state='active' AND removed_at IS NULL;
UPDATE checklist.integration_check_runs
SET state='failed', wait_reason=NULL, finished_at=clock_timestamp()
WHERE state IN ('queued','waiting','running');
