UPDATE checklist.workflow_records SET revision=revision+1,
details=details||'{"capture_state":"incomplete"}'::jsonb
WHERE project_id=$1 AND family='source_capture' AND id=$2 AND revision=$3
