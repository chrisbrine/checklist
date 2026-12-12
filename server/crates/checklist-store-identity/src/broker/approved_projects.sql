-- Distinct approved roots can share a project. Merge their machine ceiling
-- while each workspace keeps its own capability list.
INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
SELECT w.project_id,$1,1,
       CASE WHEN bool_or(c.capabilities='["full"]') THEN '["full"]'
            ELSE COALESCE(jsonb_agg(DISTINCT cap ORDER BY cap) FILTER (WHERE cap IS NOT NULL),'[]') END
FROM checklist.workspace_grants w
JOIN checklist.identity_workspace_capabilities c ON c.workspace_id=w.id
LEFT JOIN LATERAL jsonb_array_elements_text(c.capabilities) cap ON true
WHERE w.machine_id=$1
GROUP BY w.project_id
