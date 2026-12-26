SELECT jsonb_build_object('id',id,'project_id',project_id,'revision',revision,
    'project_revision',COALESCE(details->'project_revision',to_jsonb(version)),
    'brief',COALESCE(details->'brief','""'::jsonb),
    'pinned_decisions',COALESCE(details->'pinned_decisions','[]'::jsonb),
    'brief_revision',details->'brief_revision','decisions_revision',details->'decisions_revision',
    'previous_context_revision_id',details->'previous_context_revision_id','created_at',created_at,
    'origin',details->'origin')
 FROM checklist.project_revisions
 WHERE project_id=$1 AND id=$2 AND family='project_context_revision'
