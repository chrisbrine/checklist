SELECT 1 FROM checklist.object_references
WHERE project_id=$1 AND ref_id=$1 AND object_id=$2 AND ticket_id IS NULL
  AND ref_kind='project' AND representation='icon' AND active FOR SHARE
