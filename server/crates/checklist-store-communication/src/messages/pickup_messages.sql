WITH RECURSIVE resumed AS (
  SELECT o.id,o.triage_id,o.authorization_generation,o.details,ARRAY[o.id] AS ancestry
  FROM checklist.triage_orchestrations o
  WHERE o.project_id=$1 AND o.triage_id=$3 AND o.session_id=$5 AND o.ended_at IS NULL
    AND o.authorization_generation=$6 AND o.state='active' AND $4='triage_orchestrator'
  UNION ALL
  SELECT o.id,o.triage_id,o.authorization_generation,o.details,r.ancestry||o.id
  FROM resumed r JOIN checklist.triage_orchestrations o
    ON o.project_id=$1 AND o.triage_id=r.triage_id AND o.session_id=$5 AND o.state='resumed'
   AND o.id=r.details->>'resumed_from_orchestration_id'
  WHERE NOT o.id=ANY(r.ancestry)
), saved_candidates AS (
  SELECT m.id,true AS saved,m.storage_order
  FROM checklist.messages m
  WHERE m.project_id=$1 AND m.pickup_pending
    AND m.author_session_id IS DISTINCT FROM $5
    AND (m.requires_action OR m.effective_audience='all' OR
         m.effective_audience=CASE WHEN $4='triage_orchestrator' THEN 'orchestrator' ELSE 'holder' END)
    AND (m.task_id=$2 OR
         ($3::text IS NOT NULL AND m.triage_id=$3 AND m.task_id IS NULL) OR
         ($3::text IS NOT NULL AND EXISTS (SELECT 1 FROM checklist.triage_memberships tm
           WHERE tm.project_id=m.project_id AND tm.task_id=m.task_id AND tm.triage_id=$3
             AND tm.exited_at IS NULL)))
    AND NOT EXISTS (SELECT 1 FROM checklist.deliveries d WHERE d.project_id=m.project_id
                   AND d.message_id=m.id AND d.recipient_session_id=$5)
  ORDER BY m.storage_order LIMIT 51
), missed_candidates AS (
  SELECT m.id,false AS saved,m.storage_order
  FROM checklist.messages m
  WHERE $4='triage_orchestrator'
    AND m.project_id=$1 AND (m.details ? 'delivery_omissions')
    AND m.author_session_id IS DISTINCT FROM $5
    AND (m.requires_action OR m.effective_audience='all' OR m.effective_audience='orchestrator')
    AND NOT COALESCE(m.pickup_pending AND (m.task_id=$2 OR
         ($3::text IS NOT NULL AND m.triage_id=$3 AND m.task_id IS NULL) OR
         ($3::text IS NOT NULL AND EXISTS (SELECT 1 FROM checklist.triage_memberships tm
           WHERE tm.project_id=m.project_id AND tm.task_id=m.task_id AND tm.triage_id=$3
             AND tm.exited_at IS NULL))), false)
    AND EXISTS (SELECT 1 FROM jsonb_array_elements(CASE
          WHEN jsonb_typeof(m.details->'delivery_omissions')='array'
          THEN m.details->'delivery_omissions' ELSE '[]'::jsonb END) omission
        JOIN resumed r ON r.id=omission->>'orchestration_id' AND r.triage_id=omission->>'triage_id'
          AND r.authorization_generation::text=omission->>'binding_authorization_generation'
        WHERE omission->>'recipient_session_id'=$5
          AND omission->>'state'='not_delivered_binding_stale' AND cardinality(r.ancestry)>1)
    AND NOT EXISTS (SELECT 1 FROM checklist.deliveries d WHERE d.project_id=m.project_id
                   AND d.message_id=m.id AND d.recipient_session_id=$5)
  ORDER BY m.storage_order LIMIT 51
), selected AS (
  SELECT id,saved,storage_order FROM saved_candidates
  UNION ALL
  SELECT id,saved,storage_order FROM missed_candidates
)
SELECT id::text,saved FROM selected ORDER BY storage_order
