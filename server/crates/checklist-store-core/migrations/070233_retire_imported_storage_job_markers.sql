-- CL-706: move import recorded the source's `payload_too_large` attestation of each legacy
-- storage-job record over 2,000,000 bytes as an `epic_unproven_sources` row named by the
-- raw `storage_jobs.id`. Storage jobs are outside the structural index: no trigger writes
-- or clears a row under that name, and the retention proof matches current storage-job
-- documents directly (`job_edges.sql`). So nothing could resolve those rows.
-- `preview_refs::large_records` failed every closed-ticket, purge and byte-hold proof on
-- them (PURGE_LIMIT), `clear_object_reason` returned `reference_unproved` for every
-- object, and Epic deletion refused with EPIC_HISTORY_UNPROVEN.
--
-- Retire such a row only after proving what it could still guard. No key or string value
-- of the job's current documents may name an Epic, an Epic's own history event (Epic
-- deletion targets both) or a retired Epic target, with full UTF-8 byte comparison. The
-- documents are the header, every item, every descriptor page and the detached legacy
-- body: import moves a header body over 122,880 bytes to `legacy_payload_id` and keeps
-- `details` empty. A detached body that cannot be read back exactly proves nothing.
-- Import already walked each complete legacy body and wrote a raw `epic_incoming_refs` row
-- for every Epic it named, so a retired row has nothing to reindex. Every other row stays:
-- jobs that name a target, other sources, `invalid_payload` rows and events.
SET LOCAL search_path TO checklist, pg_catalog;

-- A reference proof or repair holds the corpus fence exclusively.
SELECT 1 FROM epic_reference_fence WHERE singleton FOR UPDATE;

-- The targets enter the statement as one constant array, so each string probes a hash of
-- them; a parameter array is searched linearly (about 4 times slower on production).
DO $repair$
DECLARE
    targets text;
BEGIN
    SELECT COALESCE(array_agg(target), '{}')::text INTO targets FROM (
        SELECT id::text AS target FROM epics
        UNION SELECT target::text FROM retired_epic_targets
        UNION SELECT e.id::text FROM events e
              JOIN epics epic ON (epic.project_id, epic.id) = (e.project_id, e.entity_id)
    ) named;
    EXECUTE format($sql$
        WITH imported AS MATERIALIZED (
            SELECT u.source_project_id, u.source_id, j AS job
            FROM epic_unproven_sources u
            JOIN storage_jobs j ON j.id = u.source_id AND j.project_id = u.source_project_id
            WHERE u.source_kind = 'record' AND u.reason = 'payload_too_large'
        ), documents AS (
            SELECT i.source_id, storage_job_document(i.job) AS doc FROM imported i
            UNION ALL
            SELECT i.source_id, item.descriptor FROM imported i
            JOIN storage_job_items item ON item.job_id = i.source_id
            UNION ALL
            SELECT i.source_id, to_jsonb(page) FROM imported i
            JOIN storage_job_descriptor_pages page ON page.job_id = i.source_id
            UNION ALL
            SELECT i.source_id, retention_receipt_payload((i.job).legacy_payload_id)
            FROM imported i WHERE (i.job).legacy_payload_id IS NOT NULL
        ), named AS (
            SELECT DISTINCT d.source_id FROM documents d
            WHERE d.doc IS NULL OR EXISTS (
                SELECT FROM jsonb_path_query(d.doc, 'strict $.**') AS tree(token)
                WHERE CASE jsonb_typeof(token)
                    WHEN 'object' THEN token ?| %1$L::text[]
                    WHEN 'string' THEN (token #>> '{}') COLLATE "C" = ANY(%1$L::text[])
                    ELSE false END)
        )
        DELETE FROM epic_unproven_sources u
        USING imported i
        WHERE u.source_project_id = i.source_project_id AND u.source_kind = 'record'
          AND u.source_id = i.source_id AND u.reason = 'payload_too_large'
          AND NOT EXISTS (SELECT FROM named n WHERE n.source_id = i.source_id)
    $sql$, targets);
END
$repair$;
