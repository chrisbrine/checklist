INSERT INTO checklist.commands
    (principal,command_id,project_id,method,digest,incarnation,state,receipt_kind,
     admitted_at,terminal_at,replay_until,outcome_code)
SELECT principal,$3,project_id,method,digest,incarnation,'failed','operation_error',
       statement_timestamp(),statement_timestamp(),statement_timestamp()+interval '30 days',$4
FROM checklist.commands WHERE principal=$1 AND command_id=$2
