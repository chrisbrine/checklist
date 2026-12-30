WITH journal AS NOT MATERIALIZED (
    SELECT * FROM checklist.media_deletion_journal_members WHERE job_id=$7
), erased AS NOT MATERIALIZED (
    SELECT (entry->>0) COLLATE "C" AS id, entry->>1 AS kind
    FROM checklist.storage_job_items
    CROSS JOIN LATERAL jsonb_array_elements(descriptor->'members') entry
    WHERE $6::text[] IS NULL AND job_id=$7 AND section='delete_members'
), owned AS NOT MATERIALIZED (
    SELECT id FROM unnest($2::text[]) AS supplied(id)
    UNION ALL SELECT id FROM journal WHERE target
    UNION ALL SELECT id FROM erased
), selected AS NOT MATERIALIZED (
    SELECT id FROM unnest($6::text[]) AS supplied(id)
    UNION ALL SELECT id FROM owned WHERE $6::text[] IS NULL
), media AS NOT MATERIALIZED (
    SELECT id FROM unnest($5::text[]) AS supplied(id)
    UNION ALL SELECT id FROM journal WHERE section='delete_records'
), attachments AS NOT MATERIALIZED (
    SELECT id,true AS detaching FROM unnest($3::text[]) AS supplied(id)
    UNION ALL SELECT id, section='delete_attachments' FROM journal
    WHERE section IN ('delete_attachments','kept_attachments')
), owned_tokens AS MATERIALIZED (
    SELECT ARRAY(SELECT id FROM owned) AS ids
), selected_tokens AS MATERIALIZED (
    SELECT ARRAY(SELECT id FROM selected) AS ids
), supplied_sources AS MATERIALIZED (
    SELECT checklist.epic_reference_source_id('media_records','record',jsonb_build_object('id',id)) AS id
    FROM unnest($5::text[]) ids(id)
    UNION ALL
    SELECT checklist.epic_reference_source_id('attachments','record',jsonb_build_object('id',id))
    FROM unnest($3::text[]) ids(id)
    UNION ALL
    SELECT checklist.epic_reference_source_id('storage_holds','record',jsonb_build_object('id',id))
    FROM unnest($4::text[]) ids(id)
), secondary_sources AS MATERIALIZED (
    SELECT checklist.epic_reference_source_id('object_references','record',to_jsonb(r)) AS id
    FROM (SELECT DISTINCT id COLLATE "C" AS id FROM media) m
    JOIN checklist.object_references r
      ON r.project_id=$1 AND r.ref_kind IN ('media_item_target','media_intake_row','media_candidate')
     AND r.ref_id=m.id
    UNION ALL
    SELECT checklist.epic_reference_source_id('object_references','record',to_jsonb(r))
    FROM (SELECT DISTINCT id COLLATE "C" AS id FROM attachments) a
    JOIN checklist.object_references r
      ON r.project_id=$1 AND r.ref_kind='attachment' AND r.ref_id=a.id
    UNION ALL
    SELECT checklist.epic_reference_source_id('object_references','record',to_jsonb(r))
    FROM (SELECT DISTINCT id COLLATE "C" AS id FROM owned) o
    JOIN checklist.object_references r
      ON r.project_id=$1 AND r.ref_kind IN ('attachment_import','storage_job') AND r.ref_id=o.id
    UNION ALL
    -- A lease on a media original names what it was opened for, and its row stays when it has
    -- ended. It keeps the file, which the file cleanup checks, and never a record.
    SELECT checklist.epic_reference_source_id('storage_holds','record',jsonb_build_object('id',h.id))
    FROM checklist.storage_holds h WHERE h.project_id=$1 AND h.kind='reader'
        AND h.details ? 'media_target_id'
    UNION ALL
    -- The bare ID of a ticket is a different typed identity. A ticket whose
    -- own body actually references the round is checked independently.
    SELECT checklist.epic_reference_source_id('tickets','record',jsonb_build_object('id',t.id))
    FROM (SELECT DISTINCT id COLLATE "C" AS id FROM owned) o
    JOIN checklist.tickets t ON t.project_id=$1 AND t.id=o.id
    WHERE NOT checklist.retention_references(to_jsonb(t)-'id'-'status_reason'-'status_reason_seq',(SELECT ids FROM owned_tokens))
    UNION ALL
    -- Managed bytes can have the same raw identity as a capture attachment.
    SELECT checklist.epic_reference_source_id('objects','record',jsonb_build_object('id',o.id))
    FROM (
        SELECT o.id FROM (
            SELECT DISTINCT id FROM attachments
            UNION
            SELECT DISTINCT id FROM erased WHERE kind='attachment'
        ) a
        CROSS JOIN LATERAL (
            SELECT o.id FROM checklist.objects o
             WHERE o.id = CASE WHEN pg_input_is_valid(a.id,'uuid')
                   AND a.id ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                   THEN a.id::uuid END
               AND o.project_id=$1
            UNION
            SELECT o.id FROM checklist.objects o
             WHERE o.object_series_id = CASE WHEN pg_input_is_valid(a.id,'uuid')
                   AND a.id ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                   THEN a.id::uuid END
               AND o.project_id=$1
        ) o
        GROUP BY o.id
    ) matched
    JOIN checklist.objects o ON o.id=matched.id
    WHERE NOT checklist.retention_references(to_jsonb(o)-'id'-'object_series_id',(SELECT ids FROM owned_tokens))
), owner_request AS (
    SELECT 'owner_request' AS family,h.id::text AS id FROM checklist.human_requests h
    WHERE h.project_id=$1 AND h.state NOT IN ('answered','canceled','cancelled','superseded','resolved')
      AND ((h.task_id IS NOT NULL AND (
            EXISTS(SELECT FROM checklist.media_records m JOIN selected s ON s.id=m.id
                  WHERE m.project_id=$1 AND m.task_id=h.task_id)
            OR EXISTS(SELECT FROM checklist.attachments a JOIN attachments owned ON owned.id=a.id
                      WHERE a.project_id=$1 AND a.task_id=h.task_id)))
        OR checklist.retention_references(to_jsonb(h)-'task_id',(SELECT ids FROM selected_tokens)))
    ORDER BY h.id COLLATE "C" LIMIT 1
), attachment_refs AS (
    SELECT 'attachment' AS family,a.id::text AS id
    FROM checklist.attachments a JOIN attachments member ON member.id=a.id
    WHERE a.project_id=$1 AND NOT EXISTS(SELECT FROM owned o WHERE o.id=a.id)
      AND checklist.retention_references(to_jsonb(a)-'id'-'task_id'-'details' ||
            ((a.details-'media_capture_history') - array_remove(ARRAY[
                CASE WHEN member.detaching AND EXISTS(SELECT FROM owned o WHERE o.id=a.details->>'attachment_owner_id') THEN 'attachment_owner_id' END,
                CASE WHEN member.detaching AND EXISTS(SELECT FROM owned o WHERE o.id=a.details->>'storage_job_id') THEN 'storage_job_id' END,
                CASE WHEN member.detaching AND EXISTS(SELECT FROM owned o WHERE o.id=a.details->>'media_cleanup_round_id') THEN 'media_cleanup_round_id' END
            ],NULL)),(SELECT ids FROM selected_tokens))
    ORDER BY a.id COLLATE "C" LIMIT 1
), incoming AS NOT MATERIALIZED (
    SELECT r.source_id,r.source_project_id
    FROM (SELECT DISTINCT id FROM selected) s
    CROSS JOIN LATERAL (
        SELECT r.source_id,r.source_project_id
        FROM checklist.epic_refs_to_values(s.id) r
        WHERE r.source_kind='record'
        OFFSET 0
    ) r
    UNION ALL
    SELECT r.source_id,r.source_project_id
    FROM (SELECT DISTINCT id FROM selected) s
    CROSS JOIN LATERAL (
        SELECT d.target::text AS id
        FROM checklist.epic_ref_targets d
        WHERE d.target = s.id
          AND EXISTS (SELECT 1 FROM checklist.epic_ref_shape_keys h WHERE h.target = d.id)
        LIMIT 1
    ) sk
    CROSS JOIN LATERAL checklist.epic_refs_to_keys_if_any(sk.id) r
    WHERE r.source_kind='record'
), referencing_media AS (
    SELECT 'media_round' AS family,m.id::text AS id FROM checklist.media_records m
    WHERE m.project_id=$1 AND m.family='media_round' AND m.state IS DISTINCT FROM 'tombstone'
        AND (SELECT o.id FROM owned o WHERE o.id=m.id LIMIT 1) IS NULL
        AND EXISTS(SELECT FROM checklist.epic_refs_from('record',
                checklist.epic_reference_source_id('media_records','record',jsonb_build_object('id',m.id)),
                m.project_id) r
            WHERE r.target IN (SELECT id FROM selected))
    ORDER BY m.id COLLATE "C" LIMIT 1
), unknown_sources AS (
    SELECT r.source_id,r.source_project_id FROM incoming r
    UNION ALL
    SELECT u.source_id,$1 FROM checklist.epic_unproven_sources u
    WHERE u.source_kind='record' AND (u.source_project_id=$1 OR u.source_project_id IS NULL)
), unknown_record_ref AS (
    SELECT 'record' AS family, min(r.source_id::text COLLATE "C") AS id
    FROM unknown_sources r
    WHERE r.source_project_id IS DISTINCT FROM $1 OR (
        -- A point lookup avoids rebuilding the full owned-source set every batch.
        (SELECT j.source_id FROM journal j WHERE j.source_id=r.source_id LIMIT 1) IS NULL
        AND NOT EXISTS (SELECT FROM supplied_sources s WHERE s.id=r.source_id)
        AND NOT EXISTS (SELECT FROM secondary_sources s WHERE s.id=r.source_id))
    HAVING count(*) > 0
), unknown_media_ref AS (
    SELECT m.family, m.id::text AS id FROM checklist.media_records m
    WHERE m.project_id=$1 AND m.payload_id IS NOT NULL
      AND m.state IS DISTINCT FROM 'tombstone'
      AND (SELECT member.id FROM media member WHERE member.id=m.id LIMIT 1) IS NULL
      AND checklist.retention_references(checklist.retention_receipt_payload(m.payload_id),(SELECT ids FROM selected_tokens))
    ORDER BY m.id COLLATE "C" LIMIT 1
), unknown_refs AS (
    SELECT family, id FROM (
        SELECT family, id FROM unknown_record_ref
        UNION ALL
        SELECT family, id FROM unknown_media_ref
    ) refs
    ORDER BY id COLLATE "C" LIMIT 1
)
SELECT family,id FROM (
    SELECT 0 AS rank,family,id FROM owner_request
    UNION ALL SELECT 1,family,id FROM referencing_media
    UNION ALL SELECT 2,family,id FROM attachment_refs
    UNION ALL SELECT 3,family,id FROM unknown_refs
) candidates ORDER BY rank,id COLLATE "C" LIMIT 1
