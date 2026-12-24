SELECT jsonb_build_object(
    'project_id', q.project_id,
    'triage_id', q.triage_id,
    'key', q.key,
    'name', q.name,
    'revision', q.revision,
    'member_count', q.members,
    'progress', q.progress,
    'recovery_required', q.recovery_required,
    'responsible_role', 'coordinator',
    'reason', CASE WHEN q.recovery_required THEN
        'Orchestration authorization generation changed; explicit resume required.'
    ELSE
        'Active Triage orchestrated by your session.'
    END,
    'next_action', CASE WHEN q.recovery_required THEN
        jsonb_build_object('tool', 'triage_orchestrate', 'kind', 'command', 'arguments', jsonb_build_object('project_id', q.project_id, 'triage_id', q.triage_id, 'action', 'resume', 'expected_revision', q.revision, 'reason', 'Resume orchestration after session authorization generation changed'))
    ELSE
        jsonb_build_object('tool', 'triage_list', 'kind', 'read', 'arguments', jsonb_build_object('project_id', q.project_id, 'triage_id', q.triage_id, 'detail_level', 'full'))
    END
)
FROM (
    SELECT o.project_id::text AS project_id, g.id::text AS triage_id, g.key, g.name,
           g.revision::bigint AS revision, COALESCE(o.details->>'progress', '') AS progress,
           (o.authorization_generation::bigint <> $5
            OR COALESCE((o.details->>'binding_generation')::bigint, o.authorization_generation::bigint) <> $5
            OR o.state <> 'active') AS recovery_required,
           (SELECT count(*) FROM checklist.triage_memberships m
            WHERE m.project_id = g.project_id AND m.triage_id = g.id AND m.exited_at IS NULL) AS members
    FROM checklist.triage_orchestrations o
    JOIN checklist.triages g ON g.project_id = o.project_id AND g.id = o.triage_id
    WHERE o.project_id = ANY($1::text[]) AND o.session_id = $2 AND o.ended_at IS NULL
      AND NOT g.archived
    ORDER BY g.name, g.id
    OFFSET $3 LIMIT $4
) q
