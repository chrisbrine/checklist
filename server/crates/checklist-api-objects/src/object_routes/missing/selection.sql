, capture_candidates AS MATERIALIZED (
    SELECT r.object_id,r.ref_kind,r.ref_id,r.representation
    FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
    WHERE r.project_id=$1 AND r.active AND r.ref_kind IN ('source_capture','manifest')
      AND $2='source_capture'
      AND ((CASE WHEN r.ref_kind='source_capture' THEN r.ref_id::text
                 ELSE split_part(r.representation,':',1) END) COLLATE "C")=($3::text COLLATE "C")
      AND ($4::text IS NULL OR o.object_key=$4)
)
, original AS (
    SELECT 'attachment_original' AS family,a.id::text AS record_id,a.task_id::text,a.revision::bigint,
           NULL::text AS authority_record_id,
           CASE WHEN c.count=1 THEN c.object_id ELSE NULL END AS object_id,
           false AS conflicting,CASE WHEN c.count<=1 THEN a.details->'original_loss' END AS original_loss,
           a.size::bigint AS recorded_size,
           CASE WHEN a.availability IN ('available','unavailable','damaged','original_missing')
             AND (NOT (a.details ? 'original_loss') OR a.availability='original_missing')
             THEN encode(a.sha256,'hex') END AS recorded_sha
    FROM checklist.attachments a
    CROSS JOIN LATERAL (
        SELECT count(*), (array_agg(r.object_id ORDER BY r.object_id))[1] AS object_id
        FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
        WHERE r.ref_kind='attachment' AND r.representation='original' AND r.active
          AND (r.project_id,r.ref_id)=(a.project_id,a.id)
          AND r.ticket_id IS NOT DISTINCT FROM a.task_id
          AND (o.project_id,o.bucket_role)=(a.project_id,'managed')
          AND o.ticket_id IS NOT DISTINCT FROM a.task_id
    ) c
    WHERE a.project_id=$1 AND a.id=($3::text COLLATE "C") AND a.mode='managed'
      AND a.availability NOT IN ('original_cleaned','cleaned','original_cleanup_pending')
      AND $2='attachment_original'
), other AS (
    SELECT 'source_capture' AS family,
           capture.capture_id::text AS record_id,
           r.ticket_id::text AS task_id,
           capture.revision::bigint AS revision,
           CASE WHEN r.ref_kind='manifest' THEN r.ref_id::text END AS authority_record_id,
           r.object_id,capture.conflicting,NULL::jsonb AS original_loss,NULL::bigint AS recorded_size,NULL::text AS recorded_sha
    FROM capture_links capture
    JOIN checklist.object_references r
      ON (r.object_id,r.ref_kind,r.ref_id,r.representation)
        =(capture.object_id,capture.ref_kind,capture.ref_id,capture.representation)
    JOIN checklist.objects o ON o.id=r.object_id AND o.project_id=r.project_id
        AND o.ticket_id IS NOT DISTINCT FROM r.ticket_id AND o.bucket_role='managed'
    WHERE r.project_id=$1 AND r.active AND $2='source_capture'
      AND capture.capture_id=($3::text COLLATE "C")
    UNION ALL
    SELECT CASE
             WHEN r.ref_kind='attachment' THEN 'attachment_preview'
             WHEN r.ref_kind IN ('project','project_icon') THEN 'project_icon'
             WHEN r.ref_kind='source_execution' THEN 'source_execution_output'
             ELSE 'finalized_attachment_import'
           END AS family,
           r.ref_id::text AS record_id,
           r.ticket_id::text AS task_id,
           COALESCE(a.revision,p.revision,w.revision,j.revision)::bigint AS revision,
           NULL::text AS authority_record_id,
           r.object_id,false AS conflicting,NULL::jsonb AS original_loss,NULL::bigint AS recorded_size,NULL::text AS recorded_sha
    FROM checklist.object_references r
    JOIN checklist.objects o ON o.id=r.object_id AND o.project_id=r.project_id
        AND o.ticket_id IS NOT DISTINCT FROM r.ticket_id AND o.bucket_role='managed'
    LEFT JOIN checklist.attachments a ON r.ref_kind='attachment' AND (a.project_id,a.id)=(r.project_id,r.ref_id)
        AND a.task_id IS NOT DISTINCT FROM r.ticket_id
    LEFT JOIN checklist.projects p ON r.ref_kind IN ('project','project_icon')
        AND p.id=r.ref_id AND p.id=r.project_id AND r.ticket_id IS NULL
    LEFT JOIN checklist.workflow_records w ON r.ref_kind='source_execution'
        AND (w.project_id,w.id,w.family)=(r.project_id,r.ref_id,r.ref_kind)
        AND w.task_id IS NOT DISTINCT FROM r.ticket_id
    LEFT JOIN checklist.storage_jobs j ON r.ref_kind IN ('storage_job','attachment_import')
        AND (j.project_id,j.id)=(r.project_id,r.ref_id)
        AND j.task_id IS NOT DISTINCT FROM r.ticket_id AND j.kind='attachment_import'
        AND j.state='finalized' AND j.media_round_id IS NULL AND j.details->>'attachment_owner_id' IS NULL
    WHERE r.project_id=$1 AND r.active AND r.ref_id=($3::text COLLATE "C")
      AND r.ref_kind=ANY(CASE $2
          WHEN 'attachment_preview' THEN ARRAY['attachment']
          WHEN 'project_icon' THEN ARRAY['project','project_icon']
          WHEN 'source_execution_output' THEN ARRAY['source_execution']
          WHEN 'finalized_attachment_import' THEN ARRAY['storage_job','attachment_import']
          ELSE ARRAY[]::text[] END)
      AND ( (a.id IS NOT NULL AND r.representation='preview')
         OR (p.id IS NOT NULL AND r.representation='icon')
         OR (w.id IS NOT NULL AND r.ref_kind='source_execution' AND r.representation='output'
           AND w.state IN ('passed','failed','stale','completed','canceled','stopped')
           AND w.details->'process_stop_unverified' IS DISTINCT FROM 'true'::jsonb)
         OR (j.id IS NOT NULL AND r.representation='final:original'))
), native_capture AS (
    SELECT 'source_capture' AS family,w.id::text AS record_id,w.task_id::text,w.revision::bigint,
           NULL::text AS authority_record_id,n.object_id,false AS conflicting,NULL::jsonb AS original_loss,
           NULL::bigint AS recorded_size,NULL::text AS recorded_sha
    FROM native_archives n JOIN checklist.workflow_records w ON w.project_id=$1 AND w.id=n.id AND w.family='source_capture'
    WHERE NOT n.owned_by_attachment
      AND $2='source_capture' AND n.id=($3::text COLLATE "C")
      AND NOT EXISTS (SELECT 1 FROM capture_refs c WHERE c.ref_kind='source_capture'
                      AND c.ref_id=n.id AND c.object_id=n.object_id)
), expected AS (
    SELECT 'project_icon' AS family,p.id::text AS record_id,NULL::text AS task_id,p.revision::bigint
    FROM checklist.projects p
    WHERE $2='project_icon' AND p.id=$1 AND p.id=($3::text COLLATE "C") AND p.details ? 'icon_asset'
    UNION ALL
    SELECT 'finalized_attachment_import',j.id::text,j.task_id::text,j.revision::bigint
    FROM checklist.storage_jobs j
    WHERE $2='finalized_attachment_import' AND j.project_id=$1 AND j.id=($3::text COLLATE "C")
      AND j.kind='attachment_import' AND j.state='finalized' AND j.media_round_id IS NULL
      AND j.details->>'attachment_owner_id' IS NULL
    UNION ALL
    SELECT 'source_execution_output',w.id::text,w.task_id::text,w.revision::bigint
    FROM checklist.workflow_records w
    WHERE $2='source_execution_output' AND w.project_id=$1 AND w.id=($3::text COLLATE "C")
      AND w.family='source_execution' AND w.details ? 'output_sha256'
    UNION ALL
    SELECT 'source_capture',w.id::text,w.task_id::text,w.revision::bigint
    FROM checklist.workflow_records w
    LEFT JOIN native_archives n ON n.id=w.id
    WHERE $2='source_capture' AND w.project_id=$1 AND w.id=($3::text COLLATE "C")
      AND w.family='source_capture' AND NOT COALESCE(n.owned_by_attachment,false)
      AND (w.details ? 'archive_object_id' OR w.details ? 'files')
), linked AS (
    SELECT * FROM other UNION SELECT * FROM native_capture
), required AS (
    SELECT * FROM original UNION ALL SELECT * FROM linked
    UNION ALL
    SELECT e.family,e.record_id,e.task_id,e.revision,NULL,NULL,false,NULL,NULL,NULL
    FROM expected e
    WHERE NOT EXISTS (SELECT 1 FROM linked a WHERE (a.family,a.record_id)=(e.family,e.record_id))
)
SELECT to_jsonb(target) FROM (
    SELECT q.family,q.record_id,q.task_id,q.revision,q.authority_record_id,q.object_id,
           o.revision::bigint AS object_revision,o.state,o.bucket,
           CASE WHEN NOT q.conflicting AND o.provider_version IS NULL
                  AND (q.family<>'attachment_original'
                     OR (q.recorded_size,q.recorded_sha)=(o.size,encode(o.sha256,'hex')))
                THEN o.object_key END AS relative_path,
           COALESCE(o.size::bigint,q.recorded_size) AS size,
           COALESCE(encode(o.sha256,'hex'),q.recorded_sha) AS sha256,q.original_loss,
           CASE WHEN q.family='source_capture' THEN (
        SELECT l.loss FROM capture_losses l WHERE l.subject_id=q.record_id AND l.object_id=q.object_id::text
        ORDER BY l.created_at,l.id LIMIT 1
    ) ELSE (SELECT l.details->'loss' FROM checklist.internal_receipts l
            WHERE l.project_id=$1 AND l.family='managed_file_loss' AND l.state='settled'
              AND l.subject_id=q.record_id AND l.details->>'family'=q.family
              AND l.details->>'object_id'=q.object_id::text
              AND l.details->>'authority_record_id' IS NOT DISTINCT FROM q.authority_record_id
            LIMIT 1) END AS settled_loss
    FROM required q
    LEFT JOIN checklist.objects o ON o.id=q.object_id
    WHERE (o.id IS NULL OR o.state IN ('available','missing'))
      AND q.family=$2 AND q.record_id=$3
      AND ($4::text IS NULL OR (NOT q.conflicting AND o.object_key=$4))
      AND ($4::text IS NULL OR q.authority_record_id IS NOT DISTINCT FROM $5::text)
    ORDER BY q.family COLLATE "C",q.record_id COLLATE "C",o.object_key COLLATE "C"
    LIMIT 2
) target ORDER BY target.family COLLATE "C",target.record_id COLLATE "C",target.relative_path COLLATE "C"
