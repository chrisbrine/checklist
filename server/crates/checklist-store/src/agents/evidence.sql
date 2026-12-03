SELECT octet_length(m.body)
FROM checklist.messages m
WHERE m.project_id=$1 AND m.id=$3
  AND EXISTS (SELECT FROM checklist.sessions WHERE id=$2)
  AND EXISTS (SELECT FROM checklist.agents_received_rows
              WHERE project_id=$1 AND recipient=$2 AND message_id=$3 AND visible)
