, visible AS (
    SELECT * FROM agent_projection WHERE active OR $3::boolean
), project_list AS (
    SELECT DISTINCT project_id,project_name COLLATE "C" AS project_name FROM visible
), next_projects AS (
    SELECT project_id,project_name FROM project_list
    WHERE $4::text IS NULL OR (project_name,project_id)>($4 COLLATE "C",$5::text COLLATE "C")
    ORDER BY project_name,project_id LIMIT $6
), computers AS (
    SELECT a.project_id,a.computer_id,a.computer_name,
           a.computer || jsonb_build_object(
             'last_seen',to_char(max(a.last_seen) AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
             'agents',jsonb_agg(a.agent ORDER BY a.active DESC,a.label COLLATE "C",a.session_id)) AS computer
    FROM visible a JOIN next_projects p ON p.project_id=a.project_id
    GROUP BY a.project_id,a.computer_id,a.computer_name,a.computer
)
SELECT (SELECT COALESCE(jsonb_agg(jsonb_build_array(project_id,project_name)
             ORDER BY project_name,project_id),'[]'::jsonb) FROM project_list) AS topology,
       COALESCE(jsonb_agg(jsonb_build_object('project_id',p.project_id,'project_name',p.project_name,
             'computers',p.items) ORDER BY p.project_name,p.project_id),'[]'::jsonb) AS rows
FROM (
    SELECT n.project_id,n.project_name,
           jsonb_agg(c.computer ORDER BY c.computer_name COLLATE "C",c.computer_id COLLATE "C") AS items
    FROM next_projects n JOIN computers c ON c.project_id=n.project_id
    GROUP BY n.project_id,n.project_name
) p
