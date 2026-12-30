SELECT
    CASE WHEN a.id IS NOT NULL THEN jsonb_build_object('id',a.id,'state',a.state) END AS attempt,
    CASE WHEN m.id IS NOT NULL THEN m.details || jsonb_build_object('id',m.id,'acceptance_revision',m.acceptance_revision) END AS manifest,
    CASE WHEN m.id IS NOT NULL THEN COALESCE((
        SELECT jsonb_agg(r.details || jsonb_build_object('gate',r.gate,'state',r.state,'revision',r.revision,'id',r.id)
            ORDER BY r.created_at,r.id)
        FROM checklist.review_requests r
        WHERE r.project_id=$1 AND r.task_id=s.task_id AND r.manifest_id=m.id
    ),'[]'::jsonb) ELSE '[]'::jsonb END AS requests,
    COALESCE(m.id IS NOT NULL AND t.current_manifest_id=m.id
        AND m.acceptance_revision=COALESCE((t.details->>'acceptance_revision')::bigint,1),false) AS current_target,
    CASE WHEN m.id IS NOT NULL AND t.current_manifest_id=m.id
        AND m.acceptance_revision=COALESCE((t.details->>'acceptance_revision')::bigint,1) THEN COALESCE((
        WITH latest AS (
            SELECT DISTINCT ON (gate) id,gate,state,details
            FROM checklist.review_requests
            WHERE project_id=$1 AND task_id=s.task_id AND manifest_id=m.id
            ORDER BY gate,created_at DESC,id DESC
        )
        SELECT jsonb_agg(v.id ORDER BY q.gate)
        FROM latest q
        JOIN checklist.reviews v ON v.project_id=$1 AND v.task_id=s.task_id
            AND v.manifest_id=m.id AND v.review_request_id=q.id AND v.gate=q.gate
            AND v.id=q.details->>'latest_verdict_id'
        WHERE q.state='pass' AND v.verdict='pass' AND m.details->'required_gates' ? q.gate
          AND (q.gate <> 'human_approval' OR EXISTS(
            SELECT 1 FROM checklist.request_responses rsp
            JOIN checklist.owner_proofs proof ON proof.challenge_id=rsp.proof_id
            JOIN checklist.human_requests h ON h.project_id=rsp.project_id AND h.id=rsp.request_id
            WHERE h.project_id=$1 AND h.task_id=s.task_id AND h.target_manifest_id=m.id
              AND h.id=v.details->>'human_request_id' AND rsp.id=v.details->>'human_response_id'
              AND rsp.origin='owner_verified' AND proof.action='human_request_answer'
              AND proof.principal=v.actor
              AND proof.challenge_id = CASE WHEN pg_input_is_valid(v.details->>'owner_proof_id','uuid')
                  AND (v.details->>'owner_proof_id') ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                  THEN (v.details->>'owner_proof_id')::uuid END))
    ),'[]'::jsonb) ELSE '[]'::jsonb END AS accepted_verdicts,
    CASE WHEN m.id IS NOT NULL THEN EXISTS(
        SELECT 1 FROM checklist.findings f
        WHERE f.project_id=$1 AND f.task_id=s.task_id AND f.state='open' AND f.severity<>'advice'
    ) ELSE false END AS blocks,
    CASE WHEN m.id IS NOT NULL THEN EXISTS(
        SELECT 1 FROM checklist.workflow_records w
        WHERE w.project_id=$1 AND w.task_id=s.task_id
          AND w.family='finding_resolution' AND w.state='waived'
    ) ELSE false END AS waived
FROM jsonb_to_recordset($2::jsonb) AS
    s(ord bigint,batch_id text,digest text,phase text,task_id text,target_manifest_id text)
LEFT JOIN checklist.tickets t ON t.project_id=$1 AND t.id=s.task_id
LEFT JOIN LATERAL (
    SELECT id,state FROM checklist.attempts
    WHERE project_id=$1 AND task_id=s.task_id AND details->>'batch_id'=s.batch_id
      AND details->>'batch_digest'=s.digest AND phase=s.phase
    ORDER BY started_at DESC NULLS LAST,id DESC LIMIT 1
) a ON true
LEFT JOIN LATERAL (
    SELECT id,acceptance_revision,details FROM checklist.manifests
    WHERE project_id=$1 AND task_id=s.task_id
      AND a.id IS NOT NULL AND a.state <> 'active'
      AND ((s.phase='review' AND id=s.target_manifest_id)
        OR (s.phase<>'review' AND attempt_id=a.id))
    ORDER BY created_at DESC,id DESC LIMIT 1
) m ON true
ORDER BY s.ord
