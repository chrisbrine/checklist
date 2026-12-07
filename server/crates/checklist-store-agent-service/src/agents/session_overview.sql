SELECT agent || jsonb_build_object(
    'computer',computer,
    'projects',(SELECT jsonb_agg(jsonb_build_object('project_id',project_id,'project_name',project_name)
                      ORDER BY project_name COLLATE "C",project_id) FROM session_base)
) FROM agent_projection ORDER BY project_id LIMIT 1
