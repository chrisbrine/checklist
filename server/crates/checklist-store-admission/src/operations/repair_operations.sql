-- Settle the unsettled operations whose command is semantically committed. lib.rs appends
-- `AND o.id = $1` for one operation. A recoverable operation has failed (operations_check2),
-- so the three arms below are the predicate of operations_unsettled_idx, which the scan probes.
UPDATE checklist.operations o SET state = 'succeeded', revision = o.revision + 1,
    outcome_unknown = false, recoverable = false, interruption_code = NULL,
    interruption_replay_until = NULL, terminal_at = COALESCE(o.terminal_at, clock_timestamp())
FROM checklist.operation_semantic_commits proof
WHERE o.id = proof.operation_id
  AND (o.state IN ('queued','running') OR (o.state = 'failed' AND o.recoverable)
       OR (o.state = 'failed' AND o.method = 'backup_create'))
