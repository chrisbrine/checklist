-- A same-command replay readmitted the interrupted operation; its request drives it again.
UPDATE checklist.operations SET state='queued',revision=revision+1,recoverable=false,
    outcome_unknown=false,interruption_code=NULL,interruption_replay_until=NULL,terminal_at=NULL
WHERE id=$1
