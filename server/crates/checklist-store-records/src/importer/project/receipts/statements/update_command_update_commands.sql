UPDATE checklist.commands SET method=$3,project_id=$4,incarnation=$5,
         replay_until=COALESCE($6,replay_until),
         semantic_committed=CASE WHEN state='expired' THEN $7 ELSE semantic_committed END
WHERE principal=$1 AND command_id=$2
