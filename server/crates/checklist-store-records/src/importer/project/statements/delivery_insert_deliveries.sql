INSERT INTO checklist.deliveries (project_id,id,revision,storage_order,message_id,recipient_session_id,
   recipient_generation,recipient_attempt_id,recipient_role,state,push_state,hook_state,created_at,
   updated_at,acknowledged_at,external_outcome,provider_effect_id,deduplication_ref,details)
SELECT $1,$2,$3,$4,$5,$6,
    coalesce((SELECT mapped FROM pg_temp.move_generations
        WHERE session=$6 AND source=$17->>'recipient_authorization_generation'),1),
    $7,$8,'quarantined',$9,$10,$11,$12,$13,$14,$15,$16,$17
WHERE EXISTS (SELECT FROM checklist.messages WHERE project_id=$1 AND id=$5)
  AND EXISTS (SELECT FROM checklist.session_projects WHERE project_id=$1 AND session_id=$6)
