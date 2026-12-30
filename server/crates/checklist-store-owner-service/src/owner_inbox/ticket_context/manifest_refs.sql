(
  NOT EXISTS(
    WITH valid_attachments AS MATERIALIZED (
      SELECT DISTINCT a.id::text AS att_id, encode(a.sha256,'hex') AS sha
      FROM checklist.attachments a
      JOIN checklist.object_references r
        ON r.project_id=a.project_id AND r.ticket_id=a.task_id
       AND r.ref_kind='attachment' AND r.ref_id=a.id
       AND r.representation='original' AND r.active
      JOIN checklist.objects o ON o.id=r.object_id
      WHERE a.project_id=m.project_id AND a.task_id=m.task_id
        AND a.mode='managed' AND a.availability='available' AND NOT a.unlinked
        AND o.project_id=a.project_id AND o.ticket_id=a.task_id
        AND o.bucket_role='managed' AND o.state='available'
        AND o.sha256=a.sha256 AND o.size=a.size
        AND (a.details->>'review_object_id' IS NULL
             OR o.id = CASE WHEN pg_input_is_valid(a.details->>'review_object_id','uuid')
                 AND (a.details->>'review_object_id') ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                 THEN (a.details->>'review_object_id')::uuid END)
    )
    SELECT 1 FROM (
      SELECT ref->>'artifact_id' AS att_id, ref->>'sha256' AS sha,
             (jsonb_typeof(ref)='object') AS is_obj
      FROM jsonb_array_elements(
          CASE WHEN jsonb_typeof(m.details->'evidence'->'artifact_refs')='array'
               THEN m.details->'evidence'->'artifact_refs' ELSE '[]'::jsonb END
      ) ref
      UNION ALL
      SELECT item->>'attachment_id', item->>'sha256', (jsonb_typeof(item)='object')
      FROM jsonb_array_elements(
          CASE WHEN jsonb_typeof(m.details->'evidence'->'acceptance_evidence')='array'
               THEN m.details->'evidence'->'acceptance_evidence' ELSE '[]'::jsonb END
      ) row_ev,
      jsonb_array_elements(
          CASE WHEN jsonb_typeof(row_ev->'evidence_refs')='array'
               THEN row_ev->'evidence_refs' ELSE '[]'::jsonb END
      ) item
      WHERE item->>'kind' IN ('attachment','check_runner_report')
    ) ma
    LEFT JOIN valid_attachments va
      ON ma.is_obj AND va.att_id=btrim(ma.att_id) AND va.sha=btrim(ma.sha)
    WHERE va.att_id IS NULL
  )
  AND (
    m.details->'evidence'->>'kind' IS DISTINCT FROM 'source'
    OR (
      m.attempt_id IS NOT NULL
      AND EXISTS(
        SELECT 1 FROM checklist.workflow_records w
        WHERE w.project_id=m.project_id AND w.task_id=m.task_id
          AND w.family='source_capture' AND w.state='verified'
          AND w.parent_id=m.attempt_id
          AND w.id=btrim(COALESCE(m.details->'evidence'->'source_capture'->>'capture_id',''))
          AND (w.details || jsonb_build_object('capture_id', w.id))
              = (m.details->'evidence'->'source_capture')
          AND jsonb_typeof(w.details->'sha256')='string'
          AND (w.details->>'sha256') ~ '^[0-9a-f]{64}$'
          AND (
            w.details->>'format' IS DISTINCT FROM 'checklist-source/1'
            OR (
              jsonb_typeof(w.details->'bytes')='number'
              AND jsonb_typeof(w.details->'archive_object_version')='number'
              AND jsonb_typeof(w.details->'archive_object_id')='string'
              AND jsonb_typeof(w.details->'archive_sha256')='string'
              AND jsonb_typeof(w.details->'archive_attachment_id')='string'
              AND EXISTS(
                SELECT 1 FROM checklist.objects o
                JOIN checklist.object_references r
                  ON r.object_id=o.id AND r.project_id=o.project_id AND r.ticket_id=o.ticket_id
                JOIN checklist.attachments a
                  ON a.id=r.ref_id AND a.project_id=o.project_id AND a.task_id=o.ticket_id
                WHERE o.id = CASE WHEN pg_input_is_valid(w.details->>'archive_object_id','uuid')
                    AND (w.details->>'archive_object_id') ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                    THEN (w.details->>'archive_object_id')::uuid END
                  AND o.id<>'00000000-0000-0000-0000-000000000000'::uuid
                  AND o.project_id=m.project_id AND o.ticket_id=m.task_id
                  AND o.object_version BETWEEN 1 AND 9007199254740991
                  AND o.object_version::text=w.details->>'archive_object_version'
                  AND o.size BETWEEN 1 AND 1073741824
                  AND o.size::text=w.details->>'bytes'
                  AND encode(o.sha256,'hex')=w.details->>'archive_sha256'
                  AND o.kind='source_capture' AND o.state='available'
                  AND o.bucket_role='managed' AND o.provider_version IS NULL
                  AND r.active AND r.ref_kind='attachment' AND r.representation='original'
                  AND r.ref_id=w.details->>'archive_attachment_id'
                  AND a.mode='managed' AND a.availability='available' AND NOT a.unlinked
                  AND a.size=o.size AND a.sha256=o.sha256
                  AND NOT EXISTS(
                    SELECT 1 FROM checklist.object_removal_intents ori
                    WHERE ori.object_id=o.id AND ori.state='admitted'
                  )
              )
            )
          )
      )
    )
  )
)
