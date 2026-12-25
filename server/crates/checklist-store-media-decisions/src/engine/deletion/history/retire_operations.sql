UPDATE checklist.operations SET
    state=CASE WHEN state IN ('queued','running') THEN 'failed' ELSE state END,
    intent=NULL,intent_payload_id=NULL,recoverable=false,
    interruption_code=CASE WHEN state IN ('queued','running') THEN 'OPERATION_INTERRUPTED' ELSE interruption_code END,
    terminal_at=CASE WHEN state IN ('queued','running') THEN clock_timestamp() ELSE terminal_at END,
    interruption_replay_until=CASE
        WHEN state IN ('queued','running') THEN clock_timestamp()
        WHEN interruption_code IS NOT NULL AND method<>'media_round_delete' AND $2::text IS NULL
            THEN LEAST(interruption_replay_until,clock_timestamp())
        ELSE interruption_replay_until END,
    revision=revision+1
WHERE id=ANY($1::text[]::uuid[])
  AND (state IN ('succeeded','failed') OR (state IN ('queued','running') AND method='media_intake_preview'))
