-- Resolve only the Triage membership and orchestration that existed at the
-- terminal cutoff. A subsequent receiving-grant change yields a NULL fence.
SELECT CASE WHEN g.issuer_id IS NOT NULL THEN
    jsonb_build_object('project',m.project_id,'task',m.task_id,'triage',m.triage_id,
        'session',o.session_id,'generation',o.authorization_generation,
        'grant',jsonb_build_object('project_grant_generation',g.generation,'designation',NULL))
    END
FROM LATERAL (
    SELECT project_id,task_id,triage_id FROM checklist.triage_memberships
    WHERE project_id=$1 AND task_id=$2 AND joined_at<=$3 AND (exited_at IS NULL OR exited_at>$3)
    ORDER BY joined_at DESC LIMIT 1
) m
JOIN LATERAL (
    SELECT session_id,authorization_generation FROM checklist.triage_orchestrations
    WHERE project_id=m.project_id AND triage_id=m.triage_id AND started_at<=$3
      AND ((ended_at IS NULL AND state='active') OR ended_at>$3)
    ORDER BY started_at DESC LIMIT 1
) o ON true
LEFT JOIN checklist.project_grants g ON g.project_id=m.project_id AND g.issuer_id=o.session_id
    AND g.revoked_at IS NULL AND checklist.capability_allows(g.capabilities, 'session_inbox', true)
    AND NOT EXISTS (SELECT FROM checklist.media_terminal_grant_changes c
                    WHERE c.project_id=g.project_id AND c.issuer_id=g.issuer_id AND c.revision>$4)
