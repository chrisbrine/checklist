WITH prior AS MATERIALIZED (
    SELECT workspace_id,capabilities,revoked_at
    FROM checklist.project_grants
    WHERE issuer_id=$1 AND project_id=$2
    FOR UPDATE
), eligible AS (
    SELECT CASE WHEN 'read' IN (w.permission,source.permission) THEN 'read' ELSE $7 END AS permission,
           checklist.capability_intersection(
               $8,checklist.capability_intersection(
                   COALESCE(p.capabilities,$8),COALESCE(source_caps.capabilities,$8)
               )
           ) AS capabilities
    FROM (SELECT 1) anchor
    LEFT JOIN prior p ON true
    LEFT JOIN checklist.workspace_grants w ON w.id=p.workspace_id
    LEFT JOIN checklist.workspace_grants source ON source.id=$9
    LEFT JOIN checklist.identity_workspace_capabilities source_caps ON source_caps.workspace_id=source.id
    WHERE p.revoked_at IS NULL AND w.revoked_at IS NULL
), promoted AS (
    UPDATE checklist.workspace_grants w
    SET root_ref=$3,root_fingerprint=$4,folder_key=$10,folder_path=$11,revision=w.revision+1
    FROM prior p,eligible
    WHERE w.id=p.workspace_id AND w.id='agent-project:'||$2||':'||$1
      AND w.root_ref='agent-project:'||$2 AND w.binding_scope=$5
    RETURNING w.id
), created AS (
    INSERT INTO checklist.workspace_grants
        (id,project_id,machine_id,revision,root_ref,root_fingerprint,binding_scope,permission,
         folder_key,folder_path)
    SELECT $6,$2,$1,1,$3,$4,$5,e.permission,$10,$11 FROM eligible e
    WHERE NOT EXISTS (SELECT FROM promoted)
    RETURNING id
), caps AS (
    INSERT INTO checklist.identity_workspace_capabilities(workspace_id,capabilities)
    SELECT w.id,e.capabilities FROM created w CROSS JOIN eligible e
), machine_grant AS (
    INSERT INTO checklist.project_grants AS g(project_id,issuer_id,generation,workspace_id,capabilities)
    SELECT $2,$1,1,w.id,e.capabilities FROM created w CROSS JOIN eligible e
    ON CONFLICT (project_id,issuer_id) DO UPDATE SET workspace_id=NULL
    WHERE g.workspace_id IS NOT NULL AND g.revoked_at IS NULL
)
SELECT id::text FROM promoted UNION ALL SELECT id::text FROM created
