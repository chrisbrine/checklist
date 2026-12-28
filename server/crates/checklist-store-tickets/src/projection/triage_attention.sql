WITH member_triages AS (
    SELECT m.project_id, m.task_id, g.id AS triage_id
    FROM checklist.triage_memberships m
    JOIN checklist.triages g ON g.project_id=m.project_id AND g.id=m.triage_id
    JOIN scope r ON r.project_id=m.project_id AND m.task_id=ANY(r.attention_ids)
    WHERE m.exited_at IS NULL AND NOT g.archived
), hot_triages AS (
    SELECT dt.triage_id FROM (SELECT DISTINCT project_id,triage_id FROM member_triages) dt
    WHERE EXISTS(
        SELECT 1 FROM checklist.triage_orchestrations o
        WHERE o.project_id=dt.project_id AND o.triage_id=dt.triage_id AND o.ended_at IS NULL AND o.state='active'
    ) OR EXISTS(
        SELECT 1 FROM checklist.triage_memberships n
        JOIN checklist.tickets t ON t.project_id=n.project_id AND t.id=n.task_id
        LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
        WHERE n.project_id=dt.project_id AND n.triage_id=dt.triage_id AND n.exited_at IS NULL
          AND (t.active_attempt_id IS NOT NULL OR s.category='active')
    )
)
SELECT mt.task_id::text FROM member_triages mt JOIN hot_triages ht ON ht.triage_id=mt.triage_id
