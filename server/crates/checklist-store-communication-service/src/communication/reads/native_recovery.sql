-- The caller's own recovery summary in one selected project: its latest
-- verified native closure, or a re-enrollment that left its orchestration
-- recovery_required ($4 is that orchestration, or JSON null). Reading it
-- acknowledges nothing and restores no claim.
WITH caller AS (
    SELECT s.id, s.ended_at, s.details->>'native_closure_ref' AS closure_ref,
           (s.details->>'native_closure_old_generation')::bigint AS closed_generation,
           CASE WHEN s.details->>'reenrolled_generation'=$3::bigint::text
                THEN (s.details->>'reenrolled_at')::timestamptz END AS reenrolled_at
    FROM checklist.sessions s WHERE s.id=$2
), summary AS (
    SELECT c.*, CASE WHEN c.closure_ref IS NOT NULL THEN COALESCE(w.created_at,c.ended_at) END AS closed_at,
           COALESCE(c.reenrolled_at,(SELECT min(d.created_at) FROM checklist.deliveries d
               WHERE d.project_id=$1 AND d.recipient_session_id=$2 AND d.recipient_generation=$3
                 AND d.details->>'resumed_native_closure_ref'=c.closure_ref)) AS resumed_at
    FROM caller c
    LEFT JOIN checklist.workflow_records w ON w.project_id=$1 AND w.parent_id=c.id
      AND w.family='native_closure' AND w.details->>'observation_ref'=c.closure_ref
    WHERE (c.closure_ref IS NOT NULL AND c.closed_generation<$3) OR jsonb_typeof($4::jsonb)='object'
)
SELECT jsonb_build_object(
    'summary_id',COALESCE(k.closure_ref,'reenrollment')||':'||$3::bigint::text,
    'project_id',$1::text,'session_id',$2::text,'native_closure_ref',k.closure_ref,
    'closed_at',k.closed_at,'resumed_at',k.resumed_at,
    'claims_restored',false,'reading_is_acknowledgment',false,
    'released_claims',COALESCE((SELECT jsonb_agg(claim) FROM (
        SELECT jsonb_build_object('attempt_id',a.id,'task_id',t.id,'key',t.key,'title',t.title,
          'released_at',a.ended_at,'reason',COALESCE(a.details->>'reason','Verified native closure.'),
          'recovery_step','Read task_context, then use ordinary claim pickup if eligible.') AS claim
        FROM checklist.attempts a JOIN checklist.tickets t ON t.project_id=a.project_id AND t.id=a.task_id
        WHERE a.project_id=$1 AND a.session_id=$2 AND NOT t.purged AND a.state='released'
          AND a.details->>'native_closure_ref'=k.closure_ref
        ORDER BY a.ended_at DESC,a.id LIMIT 64
    ) q),'[]'::jsonb),
    'recovery_required_orchestrations',COALESCE((SELECT jsonb_agg(jsonb_build_object(
          'triage_id',t.id,'key',t.key,'title',t.name,'orchestration_id',o.id,
          'expected_revision',t.revision,'orchestration_connection','recovery_required',
          'recovery_required_at',COALESCE((SELECT max(e.occurred_at) FROM checklist.events e
              WHERE e.project_id=$1 AND e.entity_id=t.id AND e.kind='triage_orchestration_recovery_required'
                AND e.payload->>'orchestration_id'=o.id::text),k.resumed_at),
          'recovery_step',$4::jsonb->'recovery_step','resume_command',$4::jsonb->'resume_command'))
        FROM checklist.triage_orchestrations o JOIN checklist.triages t
          ON (t.project_id,t.id)=(o.project_id,o.triage_id)
        WHERE jsonb_typeof($4::jsonb)='object' AND o.project_id=$1 AND o.session_id=$2
          AND o.triage_id=$4::jsonb->>'triage_id' AND o.ended_at IS NULL AND o.state='active'
    ),'[]'::jsonb),
    'fenced_notices',COALESCE((SELECT jsonb_agg(notice) FROM (
        SELECT jsonb_build_object('delivery_id',d.id,'message_id',d.message_id,'created_at',d.created_at,
          'subject',x.message->'subject','body',x.message->'body','state','fenced') AS notice
        FROM checklist.deliveries d CROSS JOIN LATERAL (
            SELECT MESSAGE_SUBJECT || jsonb_build_object('body',m.body) AS message
            FROM checklist.messages m MESSAGE_JOINS
            WHERE m.project_id=d.project_id AND m.id=d.message_id AND NOT COALESCE(t.purged,false)) x
        WHERE d.project_id=$1 AND d.recipient_session_id=$2 AND d.state='fenced'
          AND d.recipient_generation>=COALESCE(k.closed_generation,$3-1) AND d.recipient_generation<$3
          AND d.details->>'fence_reason' IN ('native_closure','generation_rotated')
        ORDER BY d.created_at DESC,d.id LIMIT 64
    ) q),'[]'::jsonb))
FROM summary k
