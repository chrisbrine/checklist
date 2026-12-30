SELECT u.issuer_id::text AS session, u.principal::text AS principal,
    CASE op.method WHEN 'attachment_add' THEN op.intent->>'description'
        ELSE COALESCE(a.details->>'review_report_title', c.result->>'title') END AS description
FROM checklist.attachments a
JOIN checklist.object_references r ON r.project_id=a.project_id AND r.ticket_id=a.task_id
    AND r.ref_id=a.id AND r.ref_kind='attachment' AND r.representation='original' AND r.active
JOIN checklist.objects o ON o.id=r.object_id AND o.project_id=a.project_id AND o.ticket_id=a.task_id
JOIN checklist.uploads u ON u.object_id=o.id AND u.issuer_id IS NOT NULL
JOIN checklist.operations op ON op.project_id=a.project_id AND op.principal=u.principal
    AND u.commit_command_id = CASE WHEN pg_input_is_valid(op.command_id,'uuid')
        AND op.command_id ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
        THEN op.command_id::uuid END
    AND op.incarnation=u.incarnation
    AND op.state='succeeded'
LEFT JOIN checklist.commands c ON op.method='review_evidence_add' AND c.principal=op.principal
    AND c.command_id=op.command_id AND c.project_id=a.project_id AND c.incarnation=op.incarnation
    AND c.method=op.method AND c.state='succeeded' AND c.semantic_committed
    AND c.result->>'artifact_id'=a.id AND c.result->>'sha256'=encode(o.sha256,'hex')
WHERE a.project_id=$1 AND a.task_id=$2 AND a.id=$3 AND encode(a.sha256,'hex')=$4
    AND a.mode='managed' AND a.availability='available' AND NOT a.unlinked
    AND a.details->>'origin'='worker' AND a.details->>'author'=u.principal
    AND o.kind='attachment' AND o.bucket_role='managed' AND o.state='available'
    AND o.sha256=a.sha256 AND o.size=a.size
    AND o.object_series_id = CASE WHEN pg_input_is_valid(a.id,'uuid')
        AND a.id ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
        THEN a.id::uuid END
    AND u.state='published' AND u.previous_object_id IS NULL
    AND ((op.method='attachment_add'
          AND u.id = CASE WHEN pg_input_is_valid(op.intent->>'upload_id','uuid')
              AND (op.intent->>'upload_id') ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
              THEN (op.intent->>'upload_id')::uuid END)
      OR (op.method='review_evidence_add' AND u.capability='review_evidence_add'
          AND a.details->>'evidence_class'='reviewer_report'
          AND o.id = CASE WHEN pg_input_is_valid(a.details->>'review_object_id','uuid')
              AND (a.details->>'review_object_id') ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
              THEN (a.details->>'review_object_id')::uuid END
          AND a.details->>'author_session_id'=u.issuer_id
          AND op.intent->>'task_id'=a.task_id AND op.intent->>'sha256'=encode(o.sha256,'hex')))
