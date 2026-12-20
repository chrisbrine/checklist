-- CL-772: a clear schedule lists available, trash_pending and trashed objects with a
-- due date. objects_retention_idx leaves out the trashed state, so PostgreSQL read all
-- of objects (production: 130 MB, about 40 ms per schedule). This partial index covers
-- all three states; queries limited to available and trash_pending can use it too.
-- It holds only managed objects with a due date (production: about 13 k of 243 k rows),
-- so the build stays far below the migrate-only ceiling.
SET LOCAL search_path TO checklist, pg_catalog;
SET LOCAL maintenance_work_mem = '256MB';

CREATE INDEX IF NOT EXISTS objects_retention_state_idx
    ON objects (project_id, retain_until, ticket_id, id)
    WHERE bucket_role = 'managed' AND state IN ('available','trash_pending','trashed')
      AND retain_until IS NOT NULL;
