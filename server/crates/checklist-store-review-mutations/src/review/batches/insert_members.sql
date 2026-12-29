INSERT INTO checklist.batch_members
    (project_id, batch_id, ordinal, task_id, expected_revision, snapshot)
SELECT $1, $2, u.ord, u.task_id, u.rev, u.snap
FROM unnest($3::int4[], $4::text[], $5::bigint[], $6::jsonb[])
     AS u(ord, task_id, rev, snap)
