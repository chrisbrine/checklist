WITH verified AS MATERIALIZED (
    SELECT g.id,g.created_at,g.verified_at,g.logical_bytes
    FROM checklist.backup_generations g JOIN checklist.objects m
        ON m.id=g.manifest_object AND m.sha256=g.manifest_sha256
    WHERE g.state='complete' AND g.verified_at IS NOT NULL
        AND m.bucket_role='operator_recovery' AND m.state='available'
), latest AS MATERIALIZED (
    SELECT id,state,revision,created_at,verified_at,details
    FROM checklist.backup_generations WHERE state IN ('incomplete','complete')
    ORDER BY created_at DESC,id DESC LIMIT 1
), failed_source AS MATERIALIZED (
    SELECT o.id,o.project_id,t.id AS task_id,c.sha256,o.object_version,l.created_at,
           p.name AS project_name,t.key AS ticket_key,c.locator->>'key' AS relative_path
    FROM latest l
    JOIN checklist.installation i ON i.incarnation = CASE WHEN pg_input_is_valid(l.details->>'failure_incarnation','uuid')
        AND (l.details->>'failure_incarnation') ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
        THEN (l.details->>'failure_incarnation')::uuid END
    JOIN checklist.backup_capture_locators c ON c.backup_id=l.id
       AND c.object_id=(CASE WHEN pg_input_is_valid(l.details->>'failure_object_id','uuid')
                            THEN (l.details->>'failure_object_id')::uuid END)
    JOIN checklist.backup_capture_barriers b ON b.backup_id=c.backup_id
    JOIN checklist.objects o ON (o.id,o.sha256,o.size)=(c.object_id,c.sha256,c.size)
    JOIN checklist.issuer_bindings issuer ON issuer.id=$1 AND issuer.revoked_at IS NULL
    LEFT JOIN checklist.project_grants g ON (g.project_id,g.issuer_id)=(o.project_id,$1)
       AND g.revoked_at IS NULL
    JOIN checklist.projects p ON p.id=o.project_id
    LEFT JOIN checklist.tickets t ON (t.project_id,t.id)=(o.project_id,o.ticket_id)
       AND NOT t.trashed AND NOT t.purged
    WHERE l.state='incomplete' AND l.details->>'failure_code'='NOT_FOUND'
      AND b.state='aborted' AND c.dispatch_at IS NOT NULL AND c.released_at IS NOT NULL
      AND NOT (l.details ? 'attention_dismissed_at')
      AND ((issuer.kind='owner_device' AND g.issuer_id IS NOT NULL) OR issuer.kind='browser_reader')
      AND o.bucket_role='managed'
), target_requests AS MATERIALIZED (
    SELECT h.project_id,h.task_id,h.id,h.form_revision
    FROM failed_source s
    JOIN checklist.object_references link ON link.object_id=s.id
      AND (link.project_id,link.ticket_id)=(s.project_id,s.task_id)
      AND link.representation='original' AND link.linked_at<=s.created_at
    JOIN checklist.human_requests h ON (h.project_id,h.task_id)=(s.project_id,s.task_id)
      AND h.created_at<=s.created_at AND h.target_digest=s.sha256
    WHERE (link.ref_kind='request' AND link.ref_id=h.id)
       OR (link.ref_kind='attachment' AND link.ref_id=h.target_attachment_id
           AND NOT EXISTS (
               SELECT 1 FROM checklist.object_references other
               JOIN checklist.objects o ON o.id=other.object_id
               WHERE (other.project_id,other.ticket_id,other.ref_kind,other.ref_id,other.representation)
                   =(link.project_id,link.ticket_id,link.ref_kind,link.ref_id,link.representation)
                 AND o.sha256=s.sha256 AND o.id<>s.id))
), target_responses AS MATERIALIZED (
    SELECT r.id,r.request_id,r.form_revision,r.proof_id,r.origin
    FROM failed_source s
    JOIN checklist.human_requests h ON (h.project_id,h.task_id)=(s.project_id,s.task_id)
    JOIN checklist.request_responses r ON (r.project_id,r.request_id)=(h.project_id,h.id)
      AND r.created_at<=s.created_at
    WHERE EXISTS (
        SELECT FROM target_requests q WHERE q.id=r.request_id AND q.form_revision=r.form_revision
          AND r.payload->>'target_sha256'=encode(s.sha256,'hex')
    ) OR (r.origin='owner_verified' AND r.payload @> jsonb_build_object('files',jsonb_build_array(
        jsonb_build_object('object_refs',jsonb_build_array(jsonb_build_object(
            'object_id',s.id,'object_version',s.object_version,'sha256',encode(s.sha256,'hex')))))))
      OR EXISTS (
        SELECT FROM checklist.object_references link
        WHERE (link.object_id,link.project_id,link.ticket_id)=(s.id,s.project_id,s.task_id)
          AND link.ref_kind='request_response' AND link.ref_id=r.id
          AND link.representation='original' AND link.linked_at<=s.created_at
    )
), pointed_request AS (
    SELECT min(id::text) AS id FROM (
        SELECT id FROM target_requests UNION SELECT request_id FROM target_responses
    ) r HAVING count(*)=1
), pointed_note AS (
    SELECT min(m.id::text) AS id FROM failed_source s CROSS JOIN pointed_request q
    JOIN target_responses r ON r.request_id=q.id
    JOIN checklist.messages m ON (m.project_id,m.task_id)=(s.project_id,s.task_id)
      AND m.details->>'human_request_id'=r.request_id AND m.details->>'human_response_id'=r.id
      AND m.details->>'form_revision'=r.form_revision::text AND m.created_at<=s.created_at
      AND m.kind='note' AND m.conversation_id IS NULL
    WHERE (r.origin='owner_verified' AND m.origin='owner_verified'
           AND m.owner_proof_id=r.proof_id AND m.details->>'protected_notice'='human_request_answer')
       OR (r.origin='legacy_human' AND m.origin='legacy_human' AND m.author_kind='owner')
    HAVING count(*)=1
), current_failures AS MATERIALIZED (
    SELECT g.id,g.details,o.command_id
    FROM checklist.backup_generations g
    JOIN checklist.installation i ON i.incarnation = CASE WHEN pg_input_is_valid(g.details->>'failure_incarnation','uuid')
        AND (g.details->>'failure_incarnation') ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
        THEN (g.details->>'failure_incarnation')::uuid END
    JOIN checklist.operations o ON o.id=CASE WHEN pg_input_is_valid(g.id,'uuid') THEN g.id::uuid END
          AND o.incarnation=i.incarnation
          AND o.method='backup_create' AND o.state='failed'
    WHERE g.state='incomplete' AND pg_input_is_valid(o.command_id,'uuid')
      AND pg_input_is_valid(g.details->>'failed_at','timestamp with time zone')
), capacity_attention AS (
    SELECT jsonb_build_object(
        'command_id',f.command_id,'failed_at',f.details->'failed_at','error_code',f.details->'failure_code',
        'reason',CASE WHEN f.details->>'failure_code'='BACKUP_DEADLINE_EXCEEDED' THEN 'snapshot_deadline'
                      ELSE 'snapshot_object_capacity' END,
        'next_step','Check capture limits and recovery storage before retrying the backup.') AS document
    FROM current_failures f
    WHERE f.details->>'failure_code' IN ('BACKUP_CAPACITY_EXCEEDED','BACKUP_DEADLINE_EXCEEDED')
      AND NOT EXISTS (SELECT 1 FROM verified v WHERE v.verified_at >= (f.details->>'failed_at')::timestamptz)
    ORDER BY (f.details->>'failed_at')::timestamptz DESC,f.id DESC LIMIT 1
), missing_attention AS (
    SELECT jsonb_strip_nulls(jsonb_build_object(
        'command_id',f.command_id,'failure_id',f.id,'failed_at',f.details->'failed_at',
        'error_code','BACKUP_IO_ERROR','reason','file_missing','family','managed_object',
        'record_id',s.id,'relative_path',s.relative_path,
        'project_id',s.project_id,'project_name',s.project_name,
        'task_id',s.task_id,'ticket_key',s.ticket_key,
        'request_id',(SELECT id FROM pointed_request),
        'note_id',(SELECT id FROM pointed_note),
        'note_project_id',(SELECT s.project_id FROM pointed_note),
        'next_step','Recover the exact managed object or resolve its verified loss before retrying.')) AS document
    FROM failed_source s CROSS JOIN latest l JOIN current_failures f ON f.id=l.id
    WHERE s.relative_path IS NOT NULL
), rehearsals AS (
    SELECT result.data->'verified_at' AS verified_at, g.id AS backup_id
    FROM checklist.operations o JOIN checklist.installation i ON i.incarnation=o.incarnation
    JOIN checklist.owner_proofs p ON p.challenge_id = CASE WHEN pg_input_is_valid(o.intent->>'owner_proof_id','uuid')
        AND (o.intent->>'owner_proof_id') ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
        THEN (o.intent->>'owner_proof_id')::uuid END
      AND p.command_id = CASE WHEN pg_input_is_valid(o.command_id,'uuid')
        AND o.command_id ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
        THEN o.command_id::uuid END
      AND p.principal=o.principal AND p.incarnation=i.incarnation
      AND p.action='restore_preview' AND p.project_id IS NULL
    JOIN checklist.commands c ON (c.principal,c.command_id,c.incarnation)=(o.principal,o.command_id,i.incarnation)
      AND c.state='succeeded' AND c.semantic_committed AND c.method='restore_preview' AND c.project_id IS NULL
    CROSS JOIN LATERAL (
        SELECT coalesce(c.result::jsonb,checklist.retention_receipt_payload(c.payload_id)) AS data
    ) result
    JOIN checklist.backup_generations g ON g.id=o.intent#>>'{args,backup_id}'
      AND g.id=result.data->>'backup_id' AND encode(g.manifest_sha256,'hex')=result.data->>'manifest_sha256'
    WHERE o.method='restore_preview' AND o.state='succeeded' AND o.project_id IS NULL
      AND result.data->>'state'='complete' AND g.verified_at IS NOT NULL
      AND pg_input_is_valid(result.data->>'verified_at','timestamp with time zone')
    ORDER BY o.terminal_at DESC,o.id LIMIT 1
)
SELECT jsonb_strip_nulls(jsonb_build_object(
    'automatic_backup',jsonb_build_object('status','unobserved','reason','capture_scheduler_unobserved'),
    'last_verified_backup',(
        SELECT jsonb_build_object('backup_id',id,'verified_at',verified_at)
        FROM verified ORDER BY created_at DESC,id COLLATE "C" LIMIT 1),
    'last_verified_rehearsal',(
        SELECT jsonb_build_object('backup_id',backup_id,'verified_at',verified_at,'status','verified')
        FROM rehearsals),
    'managed_bytes',(SELECT coalesce(sum(total_bytes),0)::bigint FROM checklist.object_byte_counters),
    'retained_bytes',(SELECT CASE WHEN count(*)=count(logical_bytes) THEN coalesce(sum(logical_bytes),0) END FROM verified)
)) || jsonb_build_object(
    'backup_capacity_attention',(SELECT document FROM capacity_attention),
    'backup_missing_attachment_attention',(SELECT document FROM missing_attention),
    'latest',(
    SELECT jsonb_build_object('backup_id',l.id,'state',l.state,'revision',l.revision,'verified_at',l.verified_at,
        'failure_code',l.details->'failure_code','attention_dismissed_at',l.details->'attention_dismissed_at')
        || jsonb_strip_nulls(jsonb_build_object(
            'qualification_name',l.details->'qualification_name',
            'project_id',(SELECT project_id FROM failed_source),
            'task_id',(SELECT task_id FROM failed_source),
            'request_id',(SELECT id FROM pointed_request),
            'note_id',(SELECT id FROM pointed_note)))
    FROM latest l))
