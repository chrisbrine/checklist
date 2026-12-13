-- Ticket history never hydrates conversation-only messages. A known
-- non-project visibility must permit this worker's exact session.
SELECT m.*
FROM checklist.messages m
WHERE m.project_id=$1 AND m.task_id=$2 AND $3::text IS NOT NULL
  AND m.conversation_id IS NULL
  AND NOT COALESCE(m.details->'canonical_record_invalid'='true'::jsonb,false)
  AND NOT EXISTS (
    SELECT FROM checklist.events e
    WHERE e.project_id=m.project_id AND e.entity_id=m.id
      AND e.entity_kind='message' AND e.kind='message_saved'
      AND NOT (e.visibility='project' OR e.visibility='session' AND e.visibility_key=$3))
