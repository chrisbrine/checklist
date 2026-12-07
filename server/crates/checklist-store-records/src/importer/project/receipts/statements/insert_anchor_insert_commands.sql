INSERT INTO checklist.commands (principal,command_id,project_id,method,legacy_digest,
    incarnation,admitted_at,terminal_at,state,semantic_committed)
VALUES ($1,$2,$3,$4,$5,$6,$7,$8,'accepted',false)
