UPDATE checklist.project_grants
SET workspace_id=$3,generation=generation+1,
    capabilities=CASE WHEN jsonb_typeof(capabilities)='array'
        THEN checklist.capability_intersection(capabilities,$4)
        ELSE $4 END
WHERE project_id=$1 AND issuer_id=$2 AND workspace_id IS NULL AND revoked_at IS NULL
