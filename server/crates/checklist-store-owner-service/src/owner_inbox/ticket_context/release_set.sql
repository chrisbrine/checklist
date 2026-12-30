SELECT t.id::text AS id, t.revision::bigint AS revision,
  (NOT t.archived AND NOT t.trashed AND COALESCE(t.details->>'disposition','')<>'superseded'
   AND t.readiness='ready' AND t.active_attempt_id IS NULL
   AND t.details->>'active_verification_request_id' IS NULL
   AND t.current_manifest_id IS NOT NULL
   AND t.current_manifest_id=t.details->'release_hold'->>'manifest_id'
   AND EXISTS(SELECT 1 FROM checklist.statuses s WHERE s.project_id=$1 AND s.category='done' AND NOT s.retired)
   AND NOT EXISTS(SELECT 1 FROM checklist.workflow_records w
       WHERE w.project_id=$1 AND w.task_id=t.id AND w.family='source_execution'
         AND (w.state IN ('queued','running','interrupted') OR w.details->'process_stop_unverified'='true'::jsonb))
   AND NOT EXISTS(SELECT 1 FROM checklist.human_requests h
       WHERE h.project_id=$1 AND h.task_id=t.id AND h.blocking
         AND h.state NOT IN ('answered','resolved','canceled','cancelled','superseded'))
   AND NOT EXISTS(SELECT 1 FROM checklist.relations r
       LEFT JOIN checklist.tickets pt ON pt.project_id=r.project_id AND pt.id=r.target_task_id AND r.state<>'unresolved'
       LEFT JOIN checklist.statuses ps ON ps.project_id=pt.project_id AND ps.id=pt.status_id
       WHERE r.project_id=$1 AND r.source_task_id=t.id AND r.state<>'removed'
         AND r.relation='depends_on' AND COALESCE(r.required,true)
         AND NOT (pt.id IS NOT NULL AND NOT pt.purged AND NOT pt.trashed
                  AND COALESCE(pt.details->>'disposition','open')<>'superseded' AND ps.category='done'))
   AND NOT EXISTS(SELECT 1 FROM checklist.messages msg
       WHERE msg.project_id=$1 AND msg.task_id=t.id AND msg.origin='owner_verified' AND msg.requires_action
         AND COALESCE((msg.details->>'retracted')::boolean,false)=false
         AND NOT EXISTS(SELECT 1 FROM checklist.direction_dispositions d
             WHERE (d.project_id,d.task_id,d.direction_id)=(msg.project_id,msg.task_id,msg.id)))
   AND NOT EXISTS(SELECT 1 FROM checklist.findings f
       WHERE f.project_id=$1 AND f.task_id=t.id AND f.state='open' AND f.severity<>'advice')
   AND m.id IS NOT NULL
   AND m.acceptance_revision=COALESCE((t.details->>'acceptance_revision')::bigint,1)
   AND {manifest_refs_valid}
   AND jsonb_typeof(m.details->'required_gates')='array'
   AND jsonb_array_length(m.details->'required_gates')=(
       SELECT count(*) FROM (
           SELECT DISTINCT ON (q.gate) q.id, q.gate, q.state, q.details
           FROM checklist.review_requests q
           WHERE q.project_id=$1 AND q.task_id=t.id AND q.manifest_id=m.id
           ORDER BY q.gate, q.created_at DESC, q.id DESC
       ) latest
       JOIN checklist.reviews v ON v.project_id=$1 AND v.task_id=t.id
         AND v.manifest_id=m.id AND v.review_request_id=latest.id
         AND v.gate=latest.gate AND v.id=latest.details->>'latest_verdict_id'
       WHERE latest.state='pass' AND v.verdict='pass' AND m.details->'required_gates' ? latest.gate
         AND (latest.gate<>'human_approval' OR EXISTS(
             SELECT 1 FROM checklist.request_responses rsp
             JOIN checklist.owner_proofs proof ON proof.challenge_id=rsp.proof_id
             JOIN checklist.human_requests h ON h.project_id=rsp.project_id AND h.id=rsp.request_id
             WHERE h.project_id=$1 AND h.task_id=t.id AND h.target_manifest_id=m.id
               AND h.id=v.details->>'human_request_id' AND rsp.id=v.details->>'human_response_id'
               AND rsp.origin='owner_verified' AND proof.action='human_request_answer'
               AND proof.principal=v.actor
               AND proof.challenge_id = CASE WHEN pg_input_is_valid(v.details->>'owner_proof_id','uuid')
                   AND (v.details->>'owner_proof_id') ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
                   THEN (v.details->>'owner_proof_id')::uuid END)))) AS ready,
  encode(m.digest,'hex') AS digest_hex,
  COALESCE(m.details->'evidence','null'::jsonb) AS evidence
FROM checklist.tickets t
LEFT JOIN checklist.manifests m
  ON m.project_id=$1 AND m.task_id=t.id AND m.id=t.current_manifest_id
WHERE t.project_id=$1 AND NOT t.purged AND t.details->'release_hold'->>'release_set'=$2
ORDER BY t.id
