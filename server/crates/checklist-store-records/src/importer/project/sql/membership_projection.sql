SELECT EXISTS (
  WITH expected AS (
    SELECT t.project_id,t.id AS triage,
       coalesce(m.value->>'task_id',m.value #>> '{}') AS task
    FROM checklist.triages t CROSS JOIN LATERAL jsonb_array_elements(
       CASE WHEN coalesce(jsonb_array_length(t.details->'members'),0)>0 THEN t.details->'members'
            ELSE coalesce(t.details->'task_ids','[]'::jsonb) END) m
  ), actual AS (
    SELECT project_id,triage_id AS triage,task_id AS task FROM checklist.triage_memberships
    WHERE exited_at IS NULL
  ) (SELECT * FROM expected EXCEPT SELECT * FROM actual)
    UNION ALL (SELECT * FROM actual EXCEPT SELECT * FROM expected)
) OR EXISTS (
   SELECT FROM pg_temp.move_membership_exits e
   WHERE NOT EXISTS (SELECT FROM checklist.triage_memberships m WHERE m.id=e.interval AND m.exit_id=e.d->>'id')
)
