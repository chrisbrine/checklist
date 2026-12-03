WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
, attempt AS (
    INSERT INTO checklist.attempts (project_id,id,revision,task_id,session_id,principal,phase,state,
        authorization_generation,parent_attempt_id,review_request_id,manifest_id,gate,return_triage_id,
        policy_revision,started_at,ended_at,health_progress_at,details)
    SELECT project,id,revision,d->>'task_id',d->>'session_id',d->>'principal',d->>'phase',
        CASE WHEN d->>'state'='active' THEN 'fenced' ELSE d->>'state' END,
        CASE WHEN d->>'session_id' IS NOT NULL THEN coalesce(
            (SELECT mapped FROM pg_temp.move_generations WHERE session=d->>'session_id'
                AND source=d->>'session_authorization_generation'),1) END,
        d->>'parent_attempt_id',d->>'review_request_id',d->>'manifest_id',d->>'gate',d->>'return_triage_id',
        (d->>'policy_revision')::bigint,(d->>'started_at')::timestamptz,(d->>'ended_at')::timestamptz,
        (d->>'health_progress_at')::timestamptz,d
    FROM input RETURNING project_id,id
), scopes AS (
    INSERT INTO checklist.historical_file_scopes (project_id,attempt_id,ordinal,canonical_path,declared_path,permission)
    SELECT a.project_id,a.id,scope.ordinal-1,scope.detail->>'canonical_path',
        scope.detail->>'declared_path',coalesce(scope.detail->>'permission',scope.detail->>'access')
    FROM attempt a CROSS JOIN input i
    CROSS JOIN LATERAL jsonb_array_elements(i.d->'scopes') WITH ORDINALITY scope(detail,ordinal)
    WHERE scope.detail->>'kind'='file'
)
SELECT id FROM attempt
