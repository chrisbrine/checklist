-- Run under the corpus fence after an unlocked `jobs_all.sql` scan. $3 is the
-- oldest transaction that scan's snapshot could not see. A header or item
-- written after that snapshot has an xmin no older than $3. A job that lost a
-- matching item or header is one of the scan's matched jobs, $4. Every other
-- retained job is unchanged and had no match, so these jobs give the exact
-- current edges. Freezing keeps the raw xmin, and `age` orders xids by wraparound.
WITH changed AS MATERIALIZED (
    SELECT id FROM checklist.storage_jobs WHERE age(xmin) <= age(xid($3::xid8))
    UNION
    SELECT job_id FROM checklist.storage_job_items WHERE age(xmin) <= age(xid($3::xid8))
    UNION
    SELECT unnest($4::text[]) COLLATE "C"
), retained_jobs AS NOT MATERIALIZED (
    SELECT id,project_id,to_jsonb(j) AS doc
    FROM checklist.storage_jobs j
    WHERE kind NOT IN ('ticket_object_delete','ticket_cleanup_pass')
      AND id IN (SELECT id FROM changed)
),
