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
-- (CREATE-only while 070241 is pending). Any INVALID same-named index left by an
-- interrupted CONCURRENTLY build is dropped and rebuilt before validating indisvalid.
SET LOCAL search_path TO checklist, pg_catalog;
SET LOCAL maintenance_work_mem = '256MB';

-- Heal any INVALID partial index left by an interrupted pre-fence CONCURRENTLY build.
DO $$
DECLARE
    idx_oid oid;
BEGIN
    idx_oid := pg_catalog.to_regclass('checklist.storage_jobs_active_ticket_idx');
    IF idx_oid IS NOT NULL AND EXISTS (
        SELECT 1 FROM pg_catalog.pg_index WHERE indexrelid = idx_oid AND NOT indisvalid
    ) THEN
        DROP INDEX checklist.storage_jobs_active_ticket_idx;
    END IF;
    idx_oid := pg_catalog.to_regclass('checklist.storage_jobs_active_auto_clear_idx');
    IF idx_oid IS NOT NULL AND EXISTS (
        SELECT 1 FROM pg_catalog.pg_index WHERE indexrelid = idx_oid AND NOT indisvalid
    ) THEN
        DROP INDEX checklist.storage_jobs_active_auto_clear_idx;
    END IF;
END
$$;

CREATE INDEX IF NOT EXISTS storage_jobs_active_ticket_idx
    ON storage_jobs (project_id, task_id)
    WHERE state IN ('queued', 'running') AND task_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS storage_jobs_active_auto_clear_idx
    ON storage_jobs (project_id, ((details ->> 'automatic_ticket_id') COLLATE "C"))
    WHERE state IN ('queued', 'running')
      AND kind = 'object_clear_schedule'
      AND (details ->> 'automatic_ticket_id') IS NOT NULL;

-- Never retire objects_retention_idx unless 070241's replacement is present and valid.
DO $$
DECLARE
    state_oid oid := pg_catalog.to_regclass('checklist.objects_retention_state_idx');
BEGIN
    IF state_oid IS NULL OR NOT EXISTS (
        SELECT 1 FROM pg_catalog.pg_index WHERE indexrelid = state_oid AND indisvalid
    ) THEN
        RAISE EXCEPTION '070252: refusing to drop objects_retention_idx because objects_retention_state_idx is missing or invalid';
    END IF;
END
$$;

DROP INDEX IF EXISTS objects_retention_idx;

-- Fail loudly if either required partial index is missing or not valid.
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
            RAISE EXCEPTION '070252: required index % is missing or invalid', idx_name;
        END IF;
    END LOOP;
END
$$;
