SELECT count(*)::bigint
FROM (
    SELECT 1
    FROM checklist.deliveries d
    JOIN checklist.messages m ON m.project_id = d.project_id AND m.id = d.message_id
    JOIN LATERAL checklist.broker_project_access($2, d.project_id) a ON a.session_generation = $3
    LEFT JOIN checklist.tickets t ON t.project_id = m.project_id AND t.id = m.task_id
    WHERE d.recipient_session_id = $2
      AND d.recipient_generation < $3
      AND d.project_id = ANY($1::text[])
      AND d.state = 'queued'
      AND d.acknowledged_at IS NULL
      AND NOT COALESCE(t.purged, false)
      AND NOT (d.details ?| array['owner_disconnect_ref','restore_incarnation','quarantined','carried_to_delivery_id'])
      AND NOT (d.details ? 'recipient_designation_id')
      AND d.details->'recipient_grant'->'designation' IS NULL
      AND d.details->'recipient_grant'->'project_grant_generation' =
          to_jsonb(a.generation::numeric - ($3::bigint::numeric - d.recipient_generation))
      AND d.details->'canonical_record_invalid' IS DISTINCT FROM 'true'::jsonb
      AND m.details->'canonical_record_invalid' IS DISTINCT FROM 'true'::jsonb
      AND m.details->'addressed' IS DISTINCT FROM 'true'::jsonb
      AND m.details->>'protected_notice' IS DISTINCT FROM 'work_health'
      AND ($4::text IS NULL OR d.recipient_attempt_id = $4)
      AND ($5::text IS NULL OR m.task_id = $5)
      AND ($6::text IS NULL OR COALESCE(m.triage_id, m.details->>'triage_id', d.details->>'triage_id') = $6)
      AND (
          (d.recipient_role = 'triage_orchestrator' AND EXISTS (
              SELECT 1 FROM checklist.triage_orchestrations o
              WHERE o.project_id = d.project_id AND o.session_id = $2 AND o.ended_at IS NULL AND o.state = 'active'
                AND (COALESCE(d.details->>'triage_id', m.triage_id) IS NULL
                     OR o.triage_id = COALESCE(d.details->>'triage_id', m.triage_id))
                AND (o.authorization_generation < $3
                     OR COALESCE(o.details->'binding_generation', to_jsonb(o.authorization_generation)) IS DISTINCT FROM to_jsonb($3::bigint))
          ))
          OR (d.recipient_attempt_id IS NOT NULL AND EXISTS (
              SELECT 1 FROM checklist.attempts att
              WHERE att.project_id = d.project_id AND att.id = d.recipient_attempt_id
                AND att.session_id = $2 AND att.state = 'active' AND att.authorization_generation < $3
          ))
      )
    LIMIT 201
) pending
