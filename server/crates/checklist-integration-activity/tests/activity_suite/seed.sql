-- Disposable PG 19 base project and statuses for CL-750 activity integration tests.
INSERT INTO checklist.projects (
    id, revision, name, key_prefix, agent_rule_changes, policy_revision,
    taxonomy_revision, settings_revision, context_revision, closed_days,
    next_ticket_number, next_epic_number, next_triage_number,
    created_at, updated_at, details
) VALUES (
    'proj-act', 1, 'Activity Test', 'ACT', 'allowed', 1, 1, 1, 1, 30, 1, 1, 1,
    clock_timestamp(), clock_timestamp(), '{}'::jsonb
);
INSERT INTO checklist.project_removal_fences (project_id, epoch) VALUES ('proj-act', 0);
INSERT INTO checklist.project_work_fences (project_id) VALUES ('proj-act');
INSERT INTO checklist.statuses (project_id, id, revision, name, category, sort_order, retired, updated_at) VALUES
    ('proj-act', 'proj-act-st-q', 1, 'Queued', 'queued', 1, false, clock_timestamp()),
    ('proj-act', 'proj-act-st-a', 1, 'In progress', 'active', 2, false, clock_timestamp()),
    ('proj-act', 'proj-act-st-d', 1, 'Done', 'done', 3, false, clock_timestamp()),
    ('proj-act', 'proj-act-st-c', 1, 'Canceled', 'canceled', 4, false, clock_timestamp());
