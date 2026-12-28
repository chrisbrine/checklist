, ranked AS (
    SELECT row_number() OVER (
               ORDER BY project_id COLLATE "C", is_live DESC, is_active DESC,
                        label COLLATE "C", session_id COLLATE "C"
           ) AS ordinal,
           jsonb_strip_nulls(jsonb_build_object(
               'id', session_id,
               'project_id', project_id,
               'label', label,
               'provider', provider,
               'lifecycle', lifecycle,
               'role', role,
               'observation', CASE WHEN verified_seen IS NOT NULL THEN 'observed' ELSE 'unknown' END,
               'activity', CASE WHEN is_live THEN CASE WHEN is_active THEN 'active' ELSE 'quiet' END END,
               'last_contact', to_char(verified_seen AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
               'platform', platform,
               'environment', environment,
               'stated_role', stated_role,
               'work', work
           )) || jsonb_build_object('machine_id', NULLIF(computer_id, 'unknown')) AS item
    FROM agent_rows
)
