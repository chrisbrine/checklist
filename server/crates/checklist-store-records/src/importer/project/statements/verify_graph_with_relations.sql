WITH RECURSIVE edges(project,source,target) AS (
  SELECT project_id,source_task_id,target_task_id FROM checklist.relations
  WHERE state='active' AND relation='prerequisite' AND required
), walk(project,source,target) AS (
  SELECT project,source,target FROM edges
  UNION
  SELECT walk.project,walk.source,edges.target FROM walk
  JOIN edges ON edges.project=walk.project AND edges.source=walk.target
) SELECT EXISTS (SELECT FROM walk WHERE source=target)
