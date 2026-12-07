INSERT INTO checklist.sessions (id,revision,provider,native_installation,native_conversation_id,
    native_subagent_id,authorization_generation,state,last_seen,ended_at,details)
VALUES ($1,$2,$3,$4,$5,$6,$7,'fenced',$8,$9,$10)
