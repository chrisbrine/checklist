SELECT manifest_id::text, COALESCE(array_agg(session_id ORDER BY session_id),ARRAY[]::text[])
FROM (
    SELECT manifest_id, session_id::text AS session_id
    FROM checklist.manifest_contributors
    WHERE project_id=$1 AND manifest_id=ANY($2::text[]) AND session_id IS NOT NULL
    UNION
    SELECT m.id, COALESCE(m.details->>'author_session_id',a.session_id::text)
    FROM checklist.manifests m
    LEFT JOIN checklist.attempts a ON a.project_id=m.project_id AND a.id=m.attempt_id
    WHERE m.project_id=$1 AND m.id=ANY($2::text[])
      AND COALESCE(m.details->>'author_session_id',a.session_id::text) IS NOT NULL
) contributors
GROUP BY manifest_id
