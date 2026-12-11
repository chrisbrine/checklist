SELECT seq, project_id::text,
       CASE WHEN entity_kind='project' THEN 'projects' ELSE 'tickets' END
FROM checklist.events
WHERE seq>$1 AND seq<=$2 AND visibility='project'
  AND ((project_id::text=ANY($4) AND entity_kind='project')
    OR (project_id::text=ANY($5) AND entity_kind IN ('task','status')))
ORDER BY seq
LIMIT $3
