WITH RECURSIVE capture_refs AS NOT MATERIALIZED (
    SELECT r.object_id,r.ref_kind,r.ref_id,r.representation,r.ticket_id,
           ((CASE WHEN r.ref_kind='source_capture' THEN r.ref_id::text
                  ELSE split_part(r.representation,':',1) END) COLLATE "C") AS capture_id,
           COALESCE(w.revision,m.revision)::bigint AS revision,o.state,o.size,o.sha256
    FROM checklist.object_references r
    JOIN checklist.objects o ON o.id=r.object_id AND o.project_id=r.project_id
        AND o.ticket_id IS NOT DISTINCT FROM r.ticket_id AND o.bucket_role='managed'
    LEFT JOIN checklist.workflow_records w ON r.ref_kind='source_capture'
        AND (w.project_id,w.id,w.family)=(r.project_id,r.ref_id,r.ref_kind)
        AND w.task_id IS NOT DISTINCT FROM r.ticket_id
    LEFT JOIN checklist.manifests m ON r.ref_kind='manifest'
        AND m.project_id=r.project_id AND m.id=r.ref_id AND m.task_id=r.ticket_id
        AND o.kind='source_capture' AND strpos(r.representation,':')>1
        AND length(r.representation)>strpos(r.representation,':')
    WHERE r.project_id=$1 AND r.active AND r.ref_kind IN ('source_capture','manifest')
      AND (w.id IS NOT NULL OR m.id IS NOT NULL)
), native_archives AS NOT MATERIALIZED (
    SELECT w.id,w.task_id,o.id AS object_id,a.id IS NOT NULL AS owned_by_attachment
    FROM checklist.workflow_records w
    JOIN checklist.objects o ON o.id=CASE WHEN pg_input_is_valid(w.id,'uuid')
            AND w.id ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
            THEN w.id::uuid END
        AND w.details->>'archive_object_id'=w.id
        AND (o.project_id,o.ticket_id)=(w.project_id,w.task_id)
        AND o.bucket_role='managed' AND o.kind='source_capture'
    LEFT JOIN checklist.attachments a ON (a.project_id,a.id,a.task_id)=
        (w.project_id,w.details->>'archive_attachment_id',w.task_id)
        AND a.mode='managed' AND a.availability NOT IN ('original_cleaned','cleaned','original_cleanup_pending')
        AND EXISTS (
            SELECT 1 FROM checklist.object_references r
            WHERE (r.object_id,r.ref_kind,r.ref_id,r.representation)=(o.id,'attachment',a.id,'original')
              AND (r.project_id,r.ticket_id)=(w.project_id,w.task_id) AND r.active
        )
    WHERE w.project_id=$1 AND w.family='source_capture'
), primary_capture_refs AS NOT MATERIALIZED (
    -- One authority per object. A secondary name for this object cannot
    -- suppress another object's primary file entry.
    SELECT r.*,n.object_id IS NOT NULL AS native_archive,COALESCE(n.owned_by_attachment,false) AS attachment_archive
    FROM capture_refs r
    LEFT JOIN native_archives n ON (n.id,n.object_id)=(r.capture_id,r.object_id)
    WHERE NOT EXISTS (
        -- Filter the object-local index range before checking descriptor authority.
        WITH earlier_refs AS MATERIALIZED (
            SELECT c.object_id,c.ref_kind,c.ref_id,c.representation
            FROM checklist.object_references c
            WHERE c.object_id=r.object_id AND c.project_id=$1 AND c.active
              AND c.ticket_id IS NOT DISTINCT FROM r.ticket_id
              AND ((c.ref_kind='source_capture' AND c.ref_id=r.capture_id)
                   OR (c.ref_kind='manifest' AND starts_with(c.representation,r.capture_id||':')))
              AND (c.ref_kind='manifest',c.ref_id,c.representation)
                  < (r.ref_kind='manifest',r.ref_id,r.representation)
        )
        SELECT 1 FROM earlier_refs c
        CROSS JOIN LATERAL (
            SELECT 1 FROM capture_refs p
            WHERE (p.object_id,p.ref_kind,p.ref_id,p.representation)
                =(c.object_id,c.ref_kind,c.ref_id,c.representation)
            LIMIT 1
        ) eligible
    )
), capture_links AS MATERIALIZED (
    SELECT r.object_id,r.ref_kind,r.ref_id,r.representation,r.revision,r.capture_id,aliases.conflicting
    FROM capture_candidates sought
    CROSS JOIN LATERAL (
        -- The raw seek or exact settlement selection supplies the candidates.
        SELECT p.* FROM primary_capture_refs p
        WHERE (p.object_id,p.ref_kind,p.ref_id,p.representation)
            =(sought.object_id,sought.ref_kind,sought.ref_id,sought.representation)
        LIMIT 1
    ) r
    -- Compare aliases outside the sought window. The direct record wins;
    -- embedded-only entries use the first manifest that owns their descriptor.
    CROSS JOIN LATERAL (
        WITH candidates AS MATERIALIZED (
            SELECT c.object_id,c.ref_kind,c.ref_id,c.representation,c.size,c.sha256
            FROM capture_refs c
            WHERE c.object_id<>r.object_id AND c.ticket_id IS NOT DISTINCT FROM r.ticket_id
              AND c.capture_id=r.capture_id AND c.representation=r.representation
              AND strpos(r.representation,':')>0 AND NOT r.native_archive
              AND c.state IN ('available','missing')
        ), matches AS MATERIALIZED (
            SELECT c.* FROM candidates c
            CROSS JOIN LATERAL (
                SELECT 1 FROM primary_capture_refs p
                WHERE (p.object_id,p.ref_kind,p.ref_id,p.representation)
                    =(c.object_id,c.ref_kind,c.ref_id,c.representation)
                  AND NOT p.native_archive
                LIMIT 1
            ) primary_match
        )
        SELECT EXISTS (
            SELECT 1 FROM matches c
            WHERE (c.ref_kind='manifest',c.ref_id,c.object_id,c.representation)
                  < (r.ref_kind='manifest',r.ref_id,r.object_id,r.representation)
        ) AS earlier, EXISTS (
            SELECT 1 FROM matches c
            WHERE (c.size,c.sha256)<>(r.size,r.sha256)
        ) AS conflicting
    ) aliases
    WHERE NOT aliases.earlier AND NOT r.attachment_archive
      AND (r.ref_kind<>'manifest' OR NOT r.native_archive)
), capture_losses AS NOT MATERIALIZED (
    SELECT id,subject_id,details->>'object_id' AS object_id,details->'loss' AS loss,created_at
    FROM checklist.internal_receipts
    WHERE project_id=$1 AND family='managed_file_loss' AND state='settled'
      AND details->>'family'='source_capture' AND details->'loss' IS NOT NULL
)
