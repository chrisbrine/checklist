-- Visible correction/retraction revisions of a triage note (uses messages_triage_idx).
-- $1 project_id, $2 target_message_id, $3 triage_id.
SELECT m.id::text AS id,
       m.kind AS kind,
       m.body AS body,
       m.content_source AS content_source,
       CASE m.author_kind
           WHEN 'owner' THEN 'Owner'
           WHEN 'system' THEN 'Checklist'
           ELSE COALESCE(NULLIF(m.details->>'author_display', ''), NULLIF(s.details->>'label', ''), 'Agent')
       END AS author,
       to_char(m.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS created_at
FROM checklist.messages m
LEFT JOIN checklist.conversations c ON (c.project_id, c.id) = (m.project_id, m.conversation_id)
LEFT JOIN checklist.sessions s ON s.id = m.author_session_id
WHERE m.project_id = $1 AND m.triage_id = $3
  AND m.details->>'correction_of' = $2
  AND m.kind IN ('correction', 'retraction')
  AND (
