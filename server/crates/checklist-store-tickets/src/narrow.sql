SELECT COALESCE((SELECT jsonb_object_agg(k.key,t.details->k.key) FROM unnest($3::text[]) k(key)
        WHERE t.details ? k.key),'{}'::jsonb)
    || jsonb_strip_nulls(jsonb_build_object(
    'id',t.id,
    'project_id',CASE WHEN 'project_id'=ANY($3) THEN t.project_id END,
    'key',CASE WHEN 'key'=ANY($3) THEN t.key END,
    'epic_id',CASE WHEN 'epic_id'=ANY($3) THEN t.epic_id END,
    'status_id',CASE WHEN 'status_id'=ANY($3) THEN t.status_id END,
    'title',CASE WHEN 'title'=ANY($3) THEN t.title END,
    'brief',CASE WHEN 'brief'=ANY($3) THEN t.brief END,
    'kind',CASE WHEN 'kind'=ANY($3) THEN t.kind END,
    'readiness',CASE WHEN 'readiness'=ANY($3) THEN t.readiness END,
    'priority',CASE WHEN 'priority'=ANY($3) THEN t.priority END,
    'order',CASE WHEN 'order'=ANY($3) THEN t.sort_order END,
    'revision',CASE WHEN 'revision'=ANY($3) THEN t.revision END,
    'archived',CASE WHEN 'archived'=ANY($3) THEN t.archived END,
    'trashed',CASE WHEN 'trashed'=ANY($3) THEN t.trashed END,
    'created_at',CASE WHEN 'created_at'=ANY($3) THEN t.created_at END,
    'updated_at',CASE WHEN 'updated_at'=ANY($3) THEN t.updated_at END,
    'active_attempt_id',CASE WHEN 'active_attempt_id'=ANY($3) THEN t.active_attempt_id END,
    'current_manifest_id',CASE WHEN 'current_manifest_id'=ANY($3) THEN t.current_manifest_id END,
    'status_name',CASE WHEN 'status_name'=ANY($3) THEN s.name END,
    'status_category',CASE WHEN 'status_category'=ANY($3) THEN s.category END,
    'status',CASE WHEN 'status'=ANY($3) THEN s.name END,
    'status_reason',CASE WHEN 'status_reason'=ANY($3) AND t.status_reason IS NOT NULL
        AND (CASE WHEN (t.status_reason->'has_to_status_id')='true'::jsonb
                  THEN t.status_reason->>'to_status_id'=t.status_id
                  WHEN t.status_reason->>'kind'='work_released'
                  THEN s.category IN ('queued','review') ELSE true END)
        THEN jsonb_build_object('text',t.status_reason->>'text','actor',t.status_reason->>'actor',
            'actor_display',COALESCE(t.status_reason->>'actor_display',
                CASE WHEN (t.status_reason->'owner_proof')='true'::jsonb THEN 'You' ELSE 'Agent' END),
            'at',t.status_reason->'at') END))
    || CASE WHEN t.purged AND 'purged'=ANY($3) THEN '{"purged":true}'::jsonb ELSE '{}'::jsonb END
FROM checklist.tickets t LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
WHERE t.project_id=$1 AND t.id=ANY($2::text[])
