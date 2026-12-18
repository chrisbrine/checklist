-- CL-706: move import recorded the source's `payload_too_large` attestation of each legacy
-- storage-job record over 2,000,000 bytes as an `epic_unproven_sources` row named by the
-- raw `storage_jobs.id`. Storage jobs are outside the structural index: no trigger writes
-- or clears a row under that name, and the retention proof matches current storage-job
-- documents directly (`job_edges.sql`). So nothing could resolve those rows.
-- `preview_refs::large_records` failed every closed-ticket, purge and byte-hold proof on
-- them (PURGE_LIMIT), `clear_object_reason` returned `reference_unproved` for every
-- object, and Epic deletion refused with EPIC_HISTORY_UNPROVEN.
--
-- Retire such a row only after proving what it could still guard: no key or string
-- value of the job's current header, item or descriptor-page documents names an Epic or
-- a retired Epic target (`retention_references` compares the full UTF-8 bytes). Import
-- already walked each complete legacy body and wrote a raw `epic_incoming_refs` row for
-- every Epic it named, so a retired row has nothing to reindex. A job that names one keeps
-- its row, as do markers of every other source, `invalid_payload` markers and events.
SET LOCAL search_path TO checklist, pg_catalog;

-- A reference proof or repair holds the corpus fence exclusively.
SELECT 1 FROM epic_reference_fence WHERE singleton FOR UPDATE;

WITH keys AS MATERIALIZED (
    SELECT COALESCE(array_agg(target), '{}') AS targets FROM (
        SELECT id::text AS target FROM epics
        UNION SELECT target::text FROM retired_epic_targets
    ) named
), imported AS MATERIALIZED (
    SELECT u.source_project_id, u.source_id, j AS job
    FROM epic_unproven_sources u
    JOIN storage_jobs j ON j.id = u.source_id AND j.project_id = u.source_project_id
    WHERE u.source_kind = 'record' AND u.reason = 'payload_too_large'
), proven AS (
    SELECT i.source_project_id, i.source_id FROM imported i
    WHERE NOT retention_references(storage_job_document(i.job), (SELECT targets FROM keys))
      AND NOT EXISTS (
          SELECT FROM storage_job_items item WHERE item.job_id = i.source_id
            AND retention_references(item.descriptor, (SELECT targets FROM keys)))
      AND NOT EXISTS (
          SELECT FROM storage_job_descriptor_pages page WHERE page.job_id = i.source_id
            AND retention_references(to_jsonb(page), (SELECT targets FROM keys)))
)
DELETE FROM epic_unproven_sources u
USING proven p
WHERE u.source_project_id = p.source_project_id AND u.source_kind = 'record'
  AND u.source_id = p.source_id AND u.reason = 'payload_too_large';
