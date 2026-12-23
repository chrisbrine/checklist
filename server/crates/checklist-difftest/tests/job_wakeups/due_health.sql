INSERT INTO checklist.project_work_fences (project_id) VALUES ('project-identity');
INSERT INTO checklist.epics (project_id, id, key, revision, name)
VALUES ('project-identity', 'epic', 'ID-E1', 1, 'Synthetic');
INSERT INTO checklist.statuses (project_id, id, revision, name, category, sort_order)
VALUES ('project-identity', 'active', 1, 'Active', 'active', 1),
       ('project-identity', 'queued', 1, 'Queued', 'queued', 2);
INSERT INTO checklist.tickets (project_id, id, key, revision, epic_id, status_id, title, readiness,
    created_at, health_due_at)
VALUES ('project-identity', 'quiet', 'ID-1', 1, 'epic', 'active', 'Quiet', 'ready',
    clock_timestamp() - interval '1 hour', clock_timestamp() - interval '1 minute');
-- Ticket 0 is active and its saved state is damaged. The others are finished and have none.
INSERT INTO checklist.tickets (project_id, id, key, revision, epic_id, status_id, title, readiness,
    health_due_at, details)
SELECT 'project-identity', 'due-' || n, 'ID-' || (100 + n), 1, 'epic',
       CASE WHEN n = 0 THEN 'active' ELSE 'queued' END, 'Due', 'ready',
       clock_timestamp() - interval '1 day',
       CASE WHEN n = 0 THEN '{"work_health":{"baseline":"damaged"}}' ELSE '{}' END::jsonb
FROM generate_series(0, 20) n;
