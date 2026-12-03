WITH page AS MATERIALIZED (
    SELECT r.*
    FROM unnest($1::text[]) AS p(id)
    CROSS JOIN LATERAL (
        SELECT * FROM checklist.agents_received_rows r
        WHERE r.project_id=p.id COLLATE "C" AND r.recipient=$2 AND r.visible
          AND (r.sort_task,r.sort_time,r.sort_id) >
              (CASE WHEN p.id=$3 THEN $4 ELSE '' END COLLATE "C",
               CASE WHEN p.id=$3 THEN $5 ELSE '-9223372036854775808'::bigint END,
               CASE WHEN p.id=$3 THEN $6 ELSE '' END COLLATE "C")
        ORDER BY r.sort_task,r.sort_time,r.sort_id LIMIT $7
    ) r
    WHERE p.id COLLATE "C">=$3 COLLATE "C"
    ORDER BY r.project_id,r.sort_task,r.sort_time,r.sort_id
    LIMIT $7
)
SELECT COALESCE(jsonb_agg(jsonb_build_array(
    r.project_id,r.sort_task,r.sort_time,r.sort_id,
    jsonb_build_object(
        'project_id',r.project_id,'task_id',m.task_id,'task_key',t.key,
        'ticket_status_category',st.category,'message_id',r.message_id,
        'sender',CASE m.author_kind WHEN 'owner' THEN 'You' WHEN 'system' THEN 'Checklist'
            ELSE COALESCE(NULLIF(left(sender.details->>'label',128),''),
                          NULLIF(left(m.details->>'author_display',128),''),'Agent') END,
        'origin',CASE WHEN m.origin='owner_verified' THEN 'human_ui' ELSE left(m.origin,64) END,
        'kind',left(m.kind,64),'created_at',m.created_at,'receipt',r.receipt),
    left(m.body,8193),octet_length(m.body)) ORDER BY r.project_id,r.sort_task,r.sort_time,r.sort_id),'[]'::jsonb)
FROM page r
JOIN checklist.messages m ON (m.project_id,m.id)=(r.project_id,r.message_id)
LEFT JOIN checklist.tickets t ON (t.project_id,t.id)=(m.project_id,m.task_id)
LEFT JOIN checklist.statuses st ON (st.project_id,st.id)=(t.project_id,t.status_id)
LEFT JOIN checklist.sessions sender ON sender.id=m.author_session_id
