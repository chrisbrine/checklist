INSERT INTO checklist.storage_jobs
(id,project_id,task_id,cause,media_round_id,descriptor_page_generation,storage_order,
 revision,kind,state,parent_principal,parent_command_id,created_at,updated_at,completed_at,
 details,legacy_payload_id,legacy_backup_seen_rowid,legacy_copy_retry_consumed,
 selected_bytes,retained_bytes,cleared_bytes,item_count,processed_count,last_error_code,summary)
VALUES ($1,$2,$3,$4,$5,$6,COALESCE($7,nextval('checklist.record_storage_order')),
        $8,$9,$10,$11,$12,$13,$14,$15,COALESCE($16,'{}'::jsonb),$17,$18,$19,
        COALESCE(($20::jsonb->>'selected_bytes')::bigint,$21),
        COALESCE(($20::jsonb->>'retained_bytes')::bigint,$22),
        COALESCE(($20::jsonb->>'cleared_bytes')::bigint,$23),
        COALESCE($24,($20::jsonb->>'item_count')::bigint,$25),
        COALESCE(($20::jsonb->>'processed_count')::bigint,$26),$20::jsonb->>'last_error_code',
        COALESCE(NULLIF($20::jsonb->'summary','null'::jsonb),'{}'::jsonb))
