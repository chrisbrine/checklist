INSERT INTO checklist.operations
   (id,principal,command_id,project_id,revision,method,incarnation,legacy_intent_digest,
    state,outcome_unknown,error_command_id,interruption_code,interruption_replay_until,
    removal_scope,created_at,started_at,terminal_at)
VALUES ($1,$2,$3,$4,1,$5,$6,$7,$8,$9,$10,$11,
        CASE WHEN $11::text IS NOT NULL THEN COALESCE($12,'infinity'::timestamptz) END,
        $13,$14,$15,$16)
