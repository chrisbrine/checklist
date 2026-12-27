-- Visible note detail header + request readability check (prefix before readable_request.sql).
-- $1 project_id, $2 message_id, $3 can_read_needs_you, $4 request_access.owner.
SELECT m.id::text AS id,
       m.project_id::text AS project_id,
       m.task_id::text AS task_id,
       m.triage_id::text AS triage_id,
       CASE m.author_kind
           WHEN 'owner' THEN 'Owner'
           WHEN 'system' THEN 'Checklist'
           ELSE COALESCE(NULLIF(m.details->>'author_display', ''), NULLIF(s.details->>'label', ''), 'Agent')
       END AS author,
       m.author_kind AS author_kind,
       CASE m.origin WHEN 'owner_verified' THEN 'human_ui' ELSE m.origin END AS origin,
       to_char(m.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS created_at,
       NULLIF(m.details->>'purpose', '') AS purpose,
       NULLIF(m.details->>'action_requested', '') AS action_requested,
       NULLIF(m.details->'expected_response'->>'state', '') AS reply_state,
       m.body AS body,
       m.content_source AS content_source,
       NULLIF(m.details->>'content_digest', '') AS content_digest,
       COALESCE(m.details->'retracted' = 'true'::jsonb, false) AS retracted_flag,
       COALESCE(m.details->'evidence_refs', '[]'::jsonb) AS evidence_refs,
       COALESCE(rel.items, '[]'::jsonb) AS related_json,
       CASE WHEN $3 THEN (
           SELECT r.id::text
           FROM checklist.human_requests r
           CROSS JOIN (SELECT $4::bool AS owner) scope
           WHERE r.project_id = m.project_id
             AND r.id = COALESCE(
                 NULLIF(m.details->>'human_request_id', ''),
                 NULLIF(m.details->'owner_request_ref'->>'request_id', ''),
                 NULLIF(m.details->'owner_request_ref'->>'id', '')
             )
             AND (
