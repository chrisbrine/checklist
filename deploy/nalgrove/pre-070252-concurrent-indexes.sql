-- Pre-deploy online index helper for migration 070252 (CL-778).
--
-- Run as the migration/owner role outside a transaction block BEFORE taking the
-- upgrade fence so the partial index builds on `storage_jobs` and the retirement
-- of `objects_retention_idx` (21 MB on `objects`, superseded by migration
-- 070241's `objects_retention_state_idx`) complete online without holding a
-- SHARE or ACCESS EXCLUSIVE lock or spending the 20 s fence budget.
-- Prerequisite: migration 070241 (`objects_retention_state_idx`) must already be
-- present before running `DROP INDEX CONCURRENTLY` here; otherwise run only the
-- CREATE INDEX statements pre-fence and let migration 070252 drop
-- `objects_retention_idx` inside the fence right after 070241.
-- Every statement is idempotent (`IF NOT EXISTS` / `IF EXISTS`), so migration
-- 070252 is a < 5 ms no-op once pre-applied.
--
-- Example:
--   psql -v ON_ERROR_STOP=1 -f deploy/nalgrove/pre-070252-concurrent-indexes.sql
SET maintenance_work_mem = '256MB';

CREATE INDEX CONCURRENTLY IF NOT EXISTS storage_jobs_active_ticket_idx
    ON checklist.storage_jobs (project_id, task_id)
    WHERE state IN ('queued', 'running') AND task_id IS NOT NULL;

CREATE INDEX CONCURRENTLY IF NOT EXISTS storage_jobs_active_auto_clear_idx
    ON checklist.storage_jobs (project_id, ((details ->> 'automatic_ticket_id') COLLATE "C"))
    WHERE state IN ('queued', 'running')
      AND kind = 'object_clear_schedule'
      AND (details ->> 'automatic_ticket_id') IS NOT NULL;

DROP INDEX CONCURRENTLY IF EXISTS checklist.objects_retention_idx;
