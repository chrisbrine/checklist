-- Seek one physical source at a time. Limit its indexed candidates before
-- eligibility, reference joins and object inspection. Filtered rows still advance.
-- The owner index chooses a group. The primary key enumerates every representation
-- in it before filtering, including records in the opposite activity group.
, ref_walk(ref_id,active,object_id,representation,examined) AS (
    SELECT $3::text COLLATE "C",$7::boolean,$4::uuid,$5::text,0
    UNION ALL
    SELECT COALESCE(same.ref_id,head.ref_id)::text COLLATE "C",CASE WHEN same.ref_id IS NOT NULL THEN pos.active ELSE next_group.active END,
           COALESCE(same.object_id,head.object_id),COALESCE(same.representation,head.representation),
           pos.examined+1
    FROM ref_walk pos
    LEFT JOIN LATERAL (
        SELECT r.ref_id,r.object_id,r.representation
        FROM checklist.object_references r
        WHERE (r.object_id,r.ref_kind,r.ref_id)=(pos.object_id,$2,pos.ref_id)
          AND r.representation>pos.representation
        ORDER BY r.representation LIMIT 1
    ) same ON true
    LEFT JOIN LATERAL (
        SELECT r.ref_id,r.active,r.object_id FROM checklist.object_references r
        WHERE r.project_id=$1 AND r.ref_kind=$2
          AND (r.ref_id,r.active,r.object_id)>(pos.ref_id,pos.active,pos.object_id)
          AND same.ref_id IS NULL
        ORDER BY r.ref_id,r.active,r.object_id LIMIT 1
    ) next_group ON true
    LEFT JOIN LATERAL (
        SELECT r.ref_id,r.object_id,r.representation
        FROM checklist.object_references r
        WHERE (r.object_id,r.ref_kind,r.ref_id)=(next_group.object_id,$2,next_group.ref_id)
        ORDER BY r.representation LIMIT 1
    ) head ON true
    WHERE pos.examined<$6 AND COALESCE(same.ref_id,head.ref_id) IS NOT NULL
      AND $2 IN ('attachment','project','project_icon','source_execution',
                 'storage_job','attachment_import','source_capture','manifest')
), attachments AS MATERIALIZED (
    SELECT * FROM checklist.attachments
    WHERE $2='originals' AND project_id=$1 AND id>($3::text COLLATE "C")
    ORDER BY id LIMIT $6
), refs AS MATERIALIZED (
    SELECT r.*,pos.active AS seek_active FROM ref_walk pos
    JOIN checklist.object_references r
      ON (r.object_id,r.ref_kind,r.ref_id,r.representation)=(pos.object_id,$2,pos.ref_id,pos.representation)
    WHERE pos.examined>0
), projects AS MATERIALIZED (
    SELECT * FROM checklist.projects
    WHERE $2='expected_icon' AND id=$1 AND id>($3::text COLLATE "C")
), jobs AS MATERIALIZED (
    SELECT * FROM checklist.storage_jobs
    WHERE $2='expected_import' AND project_id=$1 AND id>($3::text COLLATE "C")
    ORDER BY id LIMIT $6
), workflow AS MATERIALIZED (
    SELECT * FROM checklist.workflow_records
    WHERE $2='expected_workflow' AND project_id=$1 AND id>($3::text COLLATE "C")
    ORDER BY id LIMIT $6
), original AS (
    SELECT a.id AS seek_id,'attachment_original' AS family,a.id::text AS record_id,
           a.task_id::text,a.revision::bigint,NULL::text AS authority_record_id,c.object_id,
           CASE WHEN c.unambiguous THEN a.details->'original_loss' END AS original_loss,
           a.size::bigint AS recorded_size,
           CASE WHEN a.availability IN ('available','unavailable','damaged','original_missing')
                 AND (NOT (a.details ? 'original_loss') OR a.availability='original_missing')
                THEN encode(a.sha256,'hex') END AS recorded_sha
    FROM attachments a
    LEFT JOIN LATERAL (
        SELECT count(*)<=8 AND count(o.id)<=1 AS unambiguous,CASE WHEN count(*)<=8 AND count(o.id)=1
                                             THEN (array_agg(o.id) FILTER (WHERE o.id IS NOT NULL))[1] END AS object_id
        FROM (
            SELECT r.object_id,r.representation,r.ticket_id FROM checklist.object_references r
            WHERE (r.project_id,r.ref_kind,r.ref_id,r.active)=($1,'attachment',a.id,true)
            ORDER BY r.object_id LIMIT 9
        ) ref
        LEFT JOIN checklist.objects o ON o.id=ref.object_id AND ref.representation='original'
          AND ref.ticket_id IS NOT DISTINCT FROM a.task_id AND o.project_id=$1
          AND o.bucket_role='managed' AND o.ticket_id IS NOT DISTINCT FROM a.task_id
    ) c ON true
    WHERE a.mode='managed' AND a.availability NOT IN ('original_cleaned','cleaned','original_cleanup_pending')
), capture_candidates AS (
    SELECT object_id,ref_kind,ref_id,representation FROM refs
    WHERE active AND seek_active
      AND (ref_kind='source_capture' OR (ref_kind='manifest' AND strpos(representation,':')>1))
)
, linked AS (
    SELECT r.ref_id AS seek_id,r.object_id AS seek_object,r.representation AS seek_rep,r.seek_active,
           CASE
             WHEN r.ref_kind='attachment' THEN 'attachment_preview'
             WHEN r.ref_kind IN ('project','project_icon') THEN 'project_icon'
             WHEN r.ref_kind='source_execution' THEN 'source_execution_output'
             WHEN r.ref_kind IN ('storage_job','attachment_import') THEN 'finalized_attachment_import'
             ELSE 'source_capture'
           END AS family,
           COALESCE(capture.capture_id,r.ref_id::text) AS record_id,
           r.ticket_id::text AS task_id,
           COALESCE(a.revision,p.revision,w.revision,j.revision,capture.revision)::bigint AS revision,
           CASE WHEN r.ref_kind='manifest' THEN r.ref_id::text END AS authority_record_id,r.object_id,
           COALESCE(capture.conflicting,false) AS conflicting
    FROM refs r
    JOIN checklist.objects o ON o.id=r.object_id AND o.project_id=$1
        AND o.ticket_id IS NOT DISTINCT FROM r.ticket_id AND o.bucket_role='managed'
    LEFT JOIN checklist.attachments a ON r.ref_kind='attachment' AND (a.project_id,a.id)=($1,r.ref_id)
        AND a.task_id IS NOT DISTINCT FROM r.ticket_id AND r.representation='preview'
    LEFT JOIN checklist.projects p ON r.ref_kind IN ('project','project_icon')
        AND p.id=r.ref_id AND p.id=$1 AND r.ticket_id IS NULL AND r.representation='icon'
    LEFT JOIN checklist.workflow_records w ON r.ref_kind='source_execution' AND r.representation='output'
        AND (w.project_id,w.id,w.family)=($1,r.ref_id,r.ref_kind) AND w.task_id IS NOT DISTINCT FROM r.ticket_id
        AND w.state IN ('passed','failed','stale','completed','canceled','stopped')
        AND w.details->'process_stop_unverified' IS DISTINCT FROM 'true'::jsonb
    LEFT JOIN checklist.storage_jobs j ON r.ref_kind IN ('storage_job','attachment_import')
        AND (j.project_id,j.id)=($1,r.ref_id) AND j.task_id IS NOT DISTINCT FROM r.ticket_id
        AND j.kind='attachment_import' AND j.state='finalized' AND j.media_round_id IS NULL
        AND j.details->>'attachment_owner_id' IS NULL AND r.representation='final:original'
    LEFT JOIN capture_links capture ON (capture.object_id,capture.ref_kind,capture.ref_id,capture.representation)
        =(r.object_id,r.ref_kind,r.ref_id,r.representation)
    WHERE r.active AND r.seek_active AND r.project_id=$1
      AND (COALESCE(a.id,p.id,w.id,j.id) IS NOT NULL OR capture.object_id IS NOT NULL)
      AND NOT EXISTS (
          SELECT 1
          FROM (VALUES ('project_icon','project','icon'),
                       ('storage_job','attachment_import','final:original')) AS alias(kind,prior,rep)
          JOIN checklist.object_references earlier
            ON (earlier.object_id,earlier.ref_kind,earlier.ref_id,earlier.representation)
                =(r.object_id,alias.prior,r.ref_id,alias.rep)
          WHERE r.ref_kind=alias.kind AND earlier.project_id=$1
            AND earlier.active AND earlier.ticket_id IS NOT DISTINCT FROM r.ticket_id
      )
), expected AS (
    SELECT id AS seek_id,'project_icon' AS family,id::text AS record_id,NULL::text AS task_id,
           revision::bigint,NULL::uuid AS object_id,ARRAY['project','project_icon'] AS ref_kinds,
           'icon' AS required_rep
    FROM projects WHERE details ? 'icon_asset'
    UNION ALL
    SELECT id,'finalized_attachment_import',id::text,task_id::text,revision::bigint,NULL,
           ARRAY['storage_job','attachment_import'],'final:original'
    FROM jobs WHERE kind='attachment_import' AND state='finalized' AND media_round_id IS NULL
      AND details->>'attachment_owner_id' IS NULL
    UNION ALL
    SELECT w.id,CASE w.family WHEN 'source_capture' THEN 'source_capture' ELSE 'source_execution_output' END,
           w.id::text,w.task_id::text,w.revision::bigint,native.object_id,
           ARRAY[w.family],CASE w.family WHEN 'source_execution' THEN 'output' END
    FROM workflow w
    LEFT JOIN native_archives native ON native.id=w.id
    WHERE NOT COALESCE(native.owned_by_attachment,false) AND (
          (w.family='source_execution' AND w.details ? 'output_sha256')
       OR (w.family='source_capture' AND (w.details ? 'archive_object_id' OR w.details ? 'files')))
), required AS (
    SELECT seek_id,NULL::uuid AS seek_object,NULL::text AS seek_rep,false AS seek_active,
           family,record_id,task_id,revision,authority_record_id,object_id,false AS conflicting,original_loss,recorded_size,recorded_sha
    FROM original
    UNION ALL
    SELECT linked.*,NULL,NULL,NULL FROM linked
    UNION ALL
    SELECT e.seek_id,NULL,NULL,false,e.family,e.record_id,e.task_id,e.revision,NULL,e.object_id,false,NULL,NULL,NULL
    FROM expected e
    -- Only a qualifying linked requirement can suppress the expected fallback.
    WHERE NOT EXISTS (
        SELECT 1 FROM checklist.object_references r
        JOIN checklist.objects o ON o.id=r.object_id AND o.project_id=$1
          AND o.ticket_id IS NOT DISTINCT FROM r.ticket_id AND o.bucket_role='managed'
        WHERE r.project_id=$1 AND r.ref_kind=ANY(e.ref_kinds) AND r.ref_id=e.seek_id AND r.active
          AND (e.object_id IS NULL OR r.object_id=e.object_id)
          AND r.ticket_id::text IS NOT DISTINCT FROM e.task_id
          AND (e.required_rep IS NULL OR e.required_rep=r.representation)
          AND (e.family<>'source_execution_output' OR EXISTS (
              SELECT 1 FROM workflow w WHERE w.id=e.seek_id
                AND w.state IN ('passed','failed','stale','completed','canceled','stopped')
                AND w.details->'process_stop_unverified' IS DISTINCT FROM 'true'::jsonb))
    ) AND NOT EXISTS (
        SELECT 1 FROM capture_refs r
        WHERE e.family='source_capture' AND e.object_id IS NULL
          AND r.ref_kind='manifest' AND r.capture_id=e.record_id
          AND r.ticket_id IS NOT DISTINCT FROM e.task_id
    )
), candidates AS (
    SELECT id AS seek_id,false AS active,NULL::uuid AS seek_object,NULL::text AS seek_rep FROM attachments
    UNION ALL SELECT ref_id,seek_active,object_id,representation FROM refs
    UNION ALL SELECT id,false,NULL,NULL FROM projects
    UNION ALL SELECT id,false,NULL,NULL FROM jobs
    UNION ALL SELECT id,false,NULL,NULL FROM workflow
)
SELECT c.seek_id::text AS id,c.active,c.seek_object AS object,c.seek_rep AS representation,
       CASE WHEN q.family IS NOT NULL AND (o.id IS NULL OR o.state IN ('available','missing')) THEN
       (SELECT to_jsonb(target) FROM (
          SELECT q.family,q.record_id,q.task_id,q.revision,q.authority_record_id,q.object_id,
                 o.revision::bigint AS object_revision,o.state,o.bucket,
                 CASE WHEN NOT q.conflicting AND o.provider_version IS NULL AND
                      (q.family<>'attachment_original' OR (q.recorded_size,q.recorded_sha)=(o.size,encode(o.sha256,'hex')))
                      THEN o.object_key END AS relative_path,
                 COALESCE(o.size::bigint,q.recorded_size) AS size,
                 COALESCE(encode(o.sha256,'hex'),q.recorded_sha) AS sha256,q.original_loss,
                 CASE WHEN q.family='source_capture' AND o.state='missing' THEN (
                     SELECT true FROM capture_losses l
                     WHERE l.subject_id=q.record_id AND l.object_id=q.object_id::text LIMIT 1
                 ) END AS settled_loss
       ) target) END AS requirement
FROM candidates c LEFT JOIN required q ON c.seek_id=q.seek_id AND c.active=q.seek_active
    AND c.seek_object IS NOT DISTINCT FROM q.seek_object AND c.seek_rep IS NOT DISTINCT FROM q.seek_rep
LEFT JOIN checklist.objects o ON o.id=q.object_id
ORDER BY c.seek_id COLLATE "C",c.active,c.seek_object,c.seek_rep
