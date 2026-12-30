WITH owned_refs AS MATERIALIZED (
    SELECT r.object_id,r.representation
    FROM checklist.object_references r
    WHERE r.project_id=$1 AND (
        (r.ref_id=ANY($2) AND r.ref_kind IN ('media_item_target','media_intake_row','media_candidate'))
        OR (r.ref_id=ANY($4) AND r.ref_kind='attachment')
        OR (r.ref_id=ANY($5) AND r.ref_kind IN ('attachment_import','storage_job')))
), attachment_objects AS MATERIALIZED (
    SELECT a.id, a.keep_original, member.representation,
           CASE WHEN pg_input_is_valid(member.id,'uuid') THEN member.id::uuid END AS object_id
    FROM checklist.attachments a CROSS JOIN LATERAL (VALUES
        (COALESCE(a.details->>'object_id',a.id::text),'original'),
        (a.details->>'preview_object_id','preview')) member(id,representation)
    WHERE a.project_id=$1 AND (a.id=ANY($4) OR a.id=ANY($6))
), import_objects AS MATERIALIZED (
    SELECT j.details->>'attachment_id' AS attachment_id, member.representation,
           CASE WHEN pg_input_is_valid(member.id,'uuid') THEN member.id::uuid END AS object_id
    FROM checklist.storage_jobs j CROSS JOIN LATERAL (
        SELECT j.details->>'object_id','original'
        UNION ALL SELECT j.details->>'preview_object_id','preview'
        UNION ALL SELECT d->>'object_id',d->>'representation'
        FROM jsonb_array_elements(CASE WHEN jsonb_typeof(j.details->'objects')='array'
            THEN j.details->'objects' ELSE '[]'::jsonb END) d
    ) member(id,representation)
    WHERE j.project_id=$1 AND j.id=ANY($5) AND j.kind='attachment_import'
), kept_objects AS MATERIALIZED (
    SELECT object_id FROM attachment_objects WHERE id=ANY($6) AND object_id IS NOT NULL
    UNION SELECT object_id FROM import_objects WHERE attachment_id=ANY($6) AND object_id IS NOT NULL
    UNION SELECT object_id FROM checklist.object_references WHERE project_id=$1
        AND ref_kind='attachment' AND ref_id=ANY($6)
), selected AS MATERIALIZED (
    SELECT ids.object_id, min(ids.representation) AS representation,
           bool_or(ids.keep_original) AS keep_original
    FROM (
        SELECT object_id,representation,false AS keep_original FROM owned_refs
        UNION ALL SELECT object_id,representation,keep_original AND representation='original'
            FROM attachment_objects WHERE id=ANY($4)
        UNION ALL SELECT object_id,representation,false FROM import_objects
    ) ids
    WHERE ids.object_id IS NOT NULL AND ids.representation IS NOT NULL
      AND NOT EXISTS (SELECT FROM kept_objects k WHERE k.object_id=ids.object_id)
    GROUP BY ids.object_id
), active_holds AS MATERIALIZED (
    SELECT h.object_id,
           bool_or(h.kind='keep_original') AS has_keep_original,
           bool_or(h.kind='reader') AS has_reader
    FROM selected s
    JOIN checklist.storage_holds h ON h.object_id=s.object_id
    WHERE h.state='active'
      AND (h.expires_at IS NULL OR h.expires_at>statement_timestamp())
      AND h.kind IN ('keep_original','reader')
    GROUP BY h.object_id
), shared_refs AS MATERIALIZED (
    SELECT DISTINCT s.object_id
    FROM selected s
    JOIN checklist.objects o ON o.id=s.object_id
    JOIN checklist.object_references r ON r.object_id=s.object_id
    WHERE r.active
      -- The head of the file's own version series is no use of the file.
      AND NOT (r.ref_kind='object_series' AND r.representation='current'
          AND COALESCE(o.object_series_id = CASE WHEN pg_input_is_valid(r.ref_id,'uuid')
              AND r.ref_id ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
              THEN r.ref_id::uuid END, false))
      AND NOT (r.project_id IS NOT DISTINCT FROM $1::text AND (
          (r.ref_id=ANY($2) AND r.ref_kind IN ('media_item_target','media_intake_row','media_candidate'))
          OR (r.ref_id=ANY($4) AND r.ref_kind='attachment')
          OR (r.ref_id=ANY($5) AND r.ref_kind IN ('attachment_import','storage_job'))))
)
SELECT o.id AS object_id,o.revision::bigint,o.size::bigint,encode(o.sha256,'hex') AS sha256,
    o.kind,selected.representation,o.ticket_id::text,
    CASE
        WHEN o.project_id IS DISTINCT FROM $1 OR o.bucket_role<>'managed' THEN 'shared_reference'
        WHEN o.ticket_id IS NOT NULL THEN 'kept_with_ticket'
        WHEN selected.representation IN ('staging','staging_original','staging_preview','partial_original','partial_preview')
            THEN 'staging_requires_import_recovery'
        WHEN o.state NOT IN ('available','trash_pending') THEN 'original_unavailable'
        WHEN selected.keep_original OR o.hold OR COALESCE(ah.has_keep_original,false) THEN 'keep_original'
        WHEN sr.object_id IS NOT NULL THEN 'shared_reference'
        WHEN COALESCE(ah.has_reader,false) THEN 'reader_hold'
        ELSE 'backup_required'
    END AS reason
FROM selected
JOIN checklist.objects o ON o.id=selected.object_id
LEFT JOIN active_holds ah ON ah.object_id=o.id
LEFT JOIN shared_refs sr ON sr.object_id=o.id
ORDER BY o.id LIMIT $3
