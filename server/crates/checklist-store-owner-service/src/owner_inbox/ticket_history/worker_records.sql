    UNION ALL
    SELECT 'messages', id, created_at, jsonb_build_object(
        'revision',revision,'body',body,'kind',kind,'author',author,'author_session_id',author_session_id,
        'origin',CASE origin WHEN 'owner_verified' THEN 'human_ui' ELSE origin END,
        'requires_action',requires_action,'reply_to',reply_to,'audience',audience,
        'correction_of',details->'correction_of','retracted',details->'retracted')
    FROM visible_messages
    UNION ALL
    SELECT 'attachments', id, created_at, jsonb_build_object(
        'revision',revision,'name',name,'mode',mode,'availability',availability,
        'sha256',encode(sha256,'hex'),'size',size)
    FROM checklist.attachments WHERE $3::text IS NOT NULL AND project_id=$1 AND task_id=$2 AND NOT unlinked
    UNION ALL
    SELECT 'direction_dispositions',d.id,d.created_at,jsonb_build_object(
        'revision',d.revision,'direction_id',d.direction_id,'attempt_id',d.attempt_id,
        'actor',d.actor,'disposition',d.disposition)
    FROM checklist.direction_dispositions d JOIN visible_messages m
      ON (m.project_id,m.task_id,m.id)=(d.project_id,d.task_id,d.direction_id)
    WHERE d.project_id=$1 AND d.task_id=$2
    UNION ALL
    SELECT 'source_captures',id,created_at,jsonb_build_object(
        'revision',revision,'attempt_id',parent_id,'state',state,'actor',actor,
        'sha256',details->'archive_sha256')
    FROM checklist.workflow_records
    WHERE $3::text IS NOT NULL AND project_id=$1 AND task_id=$2 AND family='source_capture'
    UNION ALL
    SELECT 'batches',b.id,b.created_at,jsonb_build_object(
        'revision',b.revision,'phase',b.phase,'triage_id',b.triage_id,
        'policy_revision',b.policy_revision,'digest',encode(b.digest,'hex'),
        'members_complete',false,'outcomes_loaded',false,'selected_members',selected.members)
    FROM checklist.batches b CROSS JOIN LATERAL (
        SELECT jsonb_agg(jsonb_strip_nulls(jsonb_build_object(
            'task_id',m.task_id,'task_revision',m.expected_revision,'key',m.snapshot->'key',
            'title',m.snapshot->'title','review_request_id',m.snapshot->'review_request_id',
            'target_manifest_id',m.snapshot->'target_manifest_id','gate',m.snapshot->'gate'))
            ORDER BY m.ordinal) AS members
        FROM checklist.batch_members m
        WHERE (m.project_id,m.batch_id,m.task_id)=(b.project_id,b.id,$2)
    ) selected
    WHERE $3::text IS NOT NULL AND b.project_id=$1 AND selected.members IS NOT NULL
