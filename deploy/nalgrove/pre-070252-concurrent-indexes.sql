-- Pre-deploy online index helper for migration 070252 (CL-778).
--
-- Run as the migration/owner role outside a transaction block BEFORE taking the
-- upgrade fence so the partial index builds on `storage_jobs` complete online
-- without holding a SHARE lock or spending the 20 s fence budget.
--
-- Safety and idempotency:
-- - If a prior interrupted `CREATE INDEX CONCURRENTLY` left an INVALID index
--   (`pg_index.indisvalid = false`), this helper drops it via
--   `DROP INDEX CONCURRENTLY` before re-creating it, and finishes by asserting
--   both `storage_jobs_active_*` indexes exist and have `indisvalid = true`.
-- - Runs CREATE-only while migration 070241 is still pending (production is at
--   070233 with `objects_retention_idx` live at ~108k scans and no state index):
--   it refuses to drop `objects_retention_idx` unless 070241's
--   `objects_retention_state_idx` already exists and has `indisvalid = true`.
--   When 070241 is pending, migration 070252 drops `objects_retention_idx`
--   inside the fence immediately after 070241 creates the replacement index.
-- - Every statement is idempotent with migration 070252.
--
-- Example:
--   psql -X -v ON_ERROR_STOP=1 -f deploy/nalgrove/pre-070252-concurrent-indexes.sql
SET maintenance_work_mem = '256MB';

SELECT EXISTS (
    SELECT 1 FROM pg_catalog.pg_index
    WHERE indexrelid = pg_catalog.to_regclass('checklist.storage_jobs_active_ticket_idx')
      AND NOT indisvalid
) AS drop_invalid_ticket_idx \gset
\if :drop_invalid_ticket_idx
DROP INDEX CONCURRENTLY IF EXISTS checklist.storage_jobs_active_ticket_idx;
\endif

CREATE INDEX CONCURRENTLY IF NOT EXISTS storage_jobs_active_ticket_idx
    ON checklist.storage_jobs (project_id, task_id)
    WHERE state IN ('queued', 'running') AND task_id IS NOT NULL;

SELECT EXISTS (
    SELECT 1 FROM pg_catalog.pg_index
    WHERE indexrelid = pg_catalog.to_regclass('checklist.storage_jobs_active_auto_clear_idx')
      AND NOT indisvalid
) AS drop_invalid_auto_clear_idx \gset
\if :drop_invalid_auto_clear_idx
DROP INDEX CONCURRENTLY IF EXISTS checklist.storage_jobs_active_auto_clear_idx;
\endif

CREATE INDEX CONCURRENTLY IF NOT EXISTS storage_jobs_active_auto_clear_idx
    ON checklist.storage_jobs (project_id, ((details ->> 'automatic_ticket_id') COLLATE "C"))
    WHERE state IN ('queued', 'running')
      AND kind = 'object_clear_schedule'
      AND (details ->> 'automatic_ticket_id') IS NOT NULL;

-- Never drop objects_retention_idx unless 070241's objects_retention_state_idx exists and is valid.
SELECT EXISTS (
    SELECT 1 FROM pg_catalog.pg_index
    WHERE indexrelid = pg_catalog.to_regclass('checklist.objects_retention_state_idx')
      AND indisvalid
) AS can_drop_objects_retention_idx \gset
\if :can_drop_objects_retention_idx
DROP INDEX CONCURRENTLY IF EXISTS checklist.objects_retention_idx;
\else
DO $$
BEGIN
    RAISE NOTICE 'pre-070252: refusing to drop checklist.objects_retention_idx while checklist.objects_retention_state_idx (070241) is absent or invalid (CREATE-only mode; migration 070252 will drop it after 070241).';
END
$$;
\endif

-- Fail loudly if either new partial index is missing or invalid.
DO $$
DECLARE
    idx_name text;
    idx_oid oid;
BEGIN
    FOREACH idx_name IN ARRAY ARRAY[
        'checklist.storage_jobs_active_ticket_idx',
        'checklist.storage_jobs_active_auto_clear_idx'
    ] LOOP
        idx_oid := pg_catalog.to_regclass(idx_name);
        IF idx_oid IS NULL OR NOT EXISTS (
            SELECT 1 FROM pg_catalog.pg_index WHERE indexrelid = idx_oid AND indisvalid
        ) THEN
            RAISE EXCEPTION 'pre-070252: required index % is missing or invalid', idx_name;
        END IF;
    END LOOP;
END
$$;
