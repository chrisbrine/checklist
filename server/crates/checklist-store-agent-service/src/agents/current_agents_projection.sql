), agent_projection AS (
    SELECT a.*,
           jsonb_build_object('computer_id',computer_id,'name',computer_name,
             'platform',platform,'name_source',name_source) AS computer,
           jsonb_build_object('session_id',session_id,'label',label,'provider',provider,'model',model,
             'state',CASE WHEN active THEN 'active' ELSE 'quiet' END,
             'started_at',to_char(started_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
             'last_seen',to_char(last_seen AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
             'stated_role',stated_role,'work',COALESCE(items,'[]'::jsonb)) AS agent
    FROM agent_rows a
)
