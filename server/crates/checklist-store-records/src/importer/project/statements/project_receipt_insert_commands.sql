INSERT INTO checklist.commands
   (principal,command_id,project_id,method,legacy_digest,incarnation,state,result,
    payload_id,outcome_code,semantic_committed,replay_until)
VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)
