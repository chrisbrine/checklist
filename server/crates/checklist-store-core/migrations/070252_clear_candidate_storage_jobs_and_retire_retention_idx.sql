-- CL-778: index the active storage_jobs checks in automatic clear candidates
-- (checklist-store-operations maintenance/clear_candidate.sql) and retire the
-- redundant objects_retention_idx, now superseded by migration 070241's
-- objects_retention_state_idx.
--
-- Production sizes (19 Dec 2026):
--   storage_jobs: 27,798 rows (48 MB heap), 10 rows with state IN ('queued','running')
--                 and 0 rows with kind='object_clear_schedule' active.
--   objects:      243,102 rows (130 MB heap); objects_retention_idx is 21 MB.
-- Both partial indexes hold <= 1 page at rest and build in milliseconds; DROP INDEX
-- unlinks the redundant 21 MB index. For very large stores, operators can run
-- deploy/nalgrove/pre-070252-concurrent-indexes.sql online before the deploy fence
-- (once 070241 is present) so this migration is a < 5 ms no-op in --migrate-only.
SET LOCAL search_path TO checklist, pg_catalog;
SET LOCAL maintenance_work_mem = '256MB';

CREATE INDEX IF NOT EXISTS storage_jobs_active_ticket_idx
    ON storage_jobs (project_id, task_id)
    WHERE state IN ('queued', 'running') AND task_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS storage_jobs_active_auto_clear_idx
    ON storage_jobs (project_id, ((details ->> 'automatic_ticket_id') COLLATE "C"))
    WHERE state IN ('queued', 'running')
      AND kind = 'object_clear_schedule'
      AND (details ->> 'automatic_ticket_id') IS NOT NULL;

DROP INDEX IF EXISTS objects_retention_idx;
