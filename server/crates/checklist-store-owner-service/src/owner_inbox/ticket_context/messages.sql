-- Ticket history never hydrates conversation-only messages. A known
-- non-project visibility must permit this worker's exact session. Like
-- worker history and attachment reads, a trashed ticket shows no messages.
SELECT m.*
FROM checklist.messages m
WHERE m.project_id=$1 AND m.task_id=$2 AND $3::text IS NOT NULL
  AND EXISTS (SELECT FROM checklist.tickets t
      WHERE (t.project_id,t.id)=(m.project_id,m.task_id) AND NOT t.trashed AND NOT t.purged)
  AND m.conversation_id IS NULL
  AND NOT COALESCE(m.details->'canonical_record_invalid'='true'::jsonb,false)
  AND NOT EXISTS (
    SELECT FROM checklist.events e
    WHERE e.project_id=m.project_id AND e.entity_id=m.id
      AND e.occurred_at>=m.created_at
      AND e.entity_kind='message' AND e.kind='message_saved'
      AND NOT (e.visibility='project' OR e.visibility='session' AND e.visibility_key=$3))
