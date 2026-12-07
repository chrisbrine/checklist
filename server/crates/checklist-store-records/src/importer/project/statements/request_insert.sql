INSERT INTO checklist.human_requests (project_id,id,revision,storage_order,task_id,requester_kind,
   requester_label,form_revision,target_attachment_id,target_manifest_id,target_digest,
   blocking,state,owner_snoozed,created_at,updated_at,form,details,requester_session_id,requester_generation)
VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20)
