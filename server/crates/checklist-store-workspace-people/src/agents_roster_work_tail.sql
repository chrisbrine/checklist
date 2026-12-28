, visible_agents AS (
    SELECT a.*,
           row_number() OVER (
               PARTITION BY a.project_id, a.computer_id
               ORDER BY a.is_active DESC, a.label COLLATE "C", a.session_id COLLATE "C"
           ) AS session_rn,
           count(*) OVER (PARTITION BY a.project_id, a.computer_id) AS computer_sessions
    FROM agent_rows a
    WHERE a.is_active OR $3::boolean
), computers AS (
    SELECT project_id,
           computer_id,
           min(computer_label) AS label,
           min(name_source) AS name_source,
           min(platform) AS platform,
           max(computer_sessions) AS session_count,
           jsonb_agg(
               jsonb_strip_nulls(jsonb_build_object(
                   'id', session_id,
                   'project_id', project_id,
                   'label', label,
                   'provider', provider,
                   'lifecycle', lifecycle,
                   'role', role,
                   'observation', CASE WHEN verified_seen IS NOT NULL THEN 'observed' ELSE 'unknown' END,
                   'activity', CASE WHEN is_active THEN 'active' ELSE 'quiet' END,
                   'last_contact', to_char(verified_seen AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
                   'platform', platform,
                   'environment', environment,
                   'stated_role', stated_role,
                   'work', work
               )) || jsonb_build_object('machine_id', NULLIF(computer_id, 'unknown'))
               ORDER BY session_rn
           ) FILTER (WHERE session_rn <= 12) AS sessions
    FROM visible_agents
    GROUP BY project_id, computer_id
), ranked AS (
    SELECT row_number() OVER (
               ORDER BY project_id COLLATE "C", computer_id = 'unknown',
                        label COLLATE "C", computer_id COLLATE "C"
           ) AS ordinal,
           jsonb_strip_nulls(jsonb_build_object(
               'project_id', project_id,
               'id', computer_id,
               'label', label,
               'session_count', session_count::text,
               'name_source', name_source,
               'platform', platform,
               'sessions', COALESCE(sessions, '[]'::jsonb)
           )) AS item
    FROM computers
)
