WITH candidates AS MATERIALIZED (
    SELECT c.*
    FROM (SELECT unnest($3::text[]) COLLATE "C" AS project_id) AS scope
    CROSS JOIN LATERAL (
        SELECT d.id, d.project_id, d.message_id, d.recipient_role, d.state,
               d.created_at, d.acknowledged_at, d.details
        FROM checklist.deliveries d
        WHERE d.recipient_session_id = $1
          AND d.recipient_generation = $2
          AND d.project_id = scope.project_id
          AND d.state = $4::text
          AND ($5::timestamptz IS NULL OR (d.created_at, d.id, d.project_id) < ($5::timestamptz, $6::text COLLATE "C", $7::text COLLATE "C"))
        ORDER BY d.created_at DESC, d.id DESC
        LIMIT $8
    ) AS c
    ORDER BY c.created_at DESC, c.id DESC, c.project_id DESC
    LIMIT $8
)
SELECT d.id::text AS delivery_id,
       d.message_id::text AS message_id,
       d.project_id::text AS project_id,
       CASE m.origin WHEN 'owner_verified' THEN 'human_ui' ELSE m.origin END AS origin,
       m.kind,
       m.requires_action,
       COALESCE(m.details->>'addressed', 'false') = 'true' AS addressed,
       d.recipient_role,
       d.state AS delivery_state,
       d.acknowledged_at IS NOT NULL AS acknowledged,
       m.details->>'purpose' AS purpose,
       m.details->'expected_response' AS expected_response,
       d.created_at AS raw_created_at,
       (d.details ? 'recipient_grant') AS has_recipient_grant,
       (d.details->'recipient_grant'->>'project_grant_generation') AS recipient_grant_gen,
       (
           NOT COALESCE(t.purged, false)
           AND COALESCE(d.details->'canonical_record_invalid', 'false'::jsonb) IS DISTINCT FROM 'true'::jsonb
           AND COALESCE(m.details->'canonical_record_invalid', 'false'::jsonb) IS DISTINCT FROM 'true'::jsonb
           AND NOT (d.details ?| array['native_closure_ref','owner_disconnect_ref','restore_incarnation','quarantined'])
           AND NOT (d.details ? 'recipient_designation_id')
           AND (
               NOT (d.details ? 'recipient_grant')
               OR d.details->'recipient_grant'->>'project_grant_generation' IS NOT NULL
           )
           AND (
               m.conversation_id IS NULL
               OR EXISTS (
                   SELECT 1 FROM checklist.conversation_participants cp
                   WHERE cp.project_id = m.project_id
                     AND cp.conversation_id = m.conversation_id
                     AND cp.session_id = $1
                     AND cp.generation = $2
               )
           )
       ) AS visible,
       jsonb_build_object(
           'delivery_id', d.id::text,
           'message_id', d.message_id::text,
           'project_id', d.project_id::text,
           'task_id', m.task_id::text,
           'key', t.key,
           'title', t.title,
           'triage_id', COALESCE(m.triage_id, m.details->>'triage_id', d.details->>'triage_id'),
           'origin', CASE m.origin WHEN 'owner_verified' THEN 'human_ui' ELSE m.origin END,
           'kind', m.kind,
           'purpose', m.details->>'purpose',
           'action_requested', m.details->>'action_requested',
           'requires_action', m.requires_action,
           'recipient_role', d.recipient_role,
           'created_at', to_char(d.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
           'excerpt', left(m.body, 240),
           'read_route', jsonb_build_object('tool', 'session_inbox', 'kind', 'read', 'arguments', jsonb_build_object('project_id', d.project_id::text, 'delivery_id', d.id::text))
       ) AS fields
FROM candidates d
JOIN checklist.messages m ON m.project_id = d.project_id AND m.id = d.message_id
LEFT JOIN checklist.tickets t ON t.project_id = m.project_id AND t.id = m.task_id
ORDER BY d.created_at DESC, d.id DESC, d.project_id DESC
