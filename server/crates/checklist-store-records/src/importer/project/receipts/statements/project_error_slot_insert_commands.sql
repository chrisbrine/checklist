INSERT INTO checklist.commands (principal,command_id,project_id,method,legacy_digest,incarnation,
   state,receipt_kind,replay_until)
VALUES ($1,$2,$3,$4,$5,$6,'expired','operation_error',$7)
ON CONFLICT (principal,command_id) DO UPDATE
SET receipt_kind=EXCLUDED.receipt_kind,project_id=EXCLUDED.project_id,method=EXCLUDED.method,
    incarnation=EXCLUDED.incarnation,semantic_committed=false,
    replay_until=COALESCE(EXCLUDED.replay_until,checklist.commands.replay_until)
