SELECT is_review, prio, started_at, attempt_id, item FROM (
  (
    SELECT false AS is_review,
           (CASE COALESCE(t.priority, 'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
                 WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END)::int4 AS prio,
           a.started_at,
           a.id::text AS attempt_id,
           jsonb_build_object(
               'claim_state', CASE
                   WHEN a.authorization_generation::bigint IS DISTINCT FROM $3 THEN 'changed_generation'
                   WHEN a.details->>'returned_from_review_id' IS NOT NULL THEN 'returned_claim'
                   ELSE 'active_claim'
               END,
               'project_id', a.project_id::text,
               'task_id', t.id::text,
               'key', t.key,
               'title', t.title,
               'task_revision', t.revision::bigint,
               'priority', COALESCE(t.priority, 'normal'),
               'attempt_id', a.id::text,
               'attempt_revision', a.revision::bigint,
               'phase', a.phase,
               'progress', COALESCE(a.details->>'progress', ''),
               'waiting_for_resource', a.details->>'waiting_for_resource',
               'pending_policy_revision', (a.details->>'pending_policy_revision')::bigint,
               'review_request_id', a.review_request_id::text,
               'target_manifest_id', a.manifest_id::text,
               'gate', a.gate,
               'responsible_role', 'implementer',
               'reason', CASE
                   WHEN a.authorization_generation::bigint IS DISTINCT FROM $3 THEN 'Session authorization generation changed; inspect work_resume before mutating.'
                   WHEN a.details->>'returned_from_review_id' IS NOT NULL THEN 'Implementation attempt returned from review; inspect work_resume and re-claim to continue.'
                   WHEN (a.details->>'pending_policy_revision')::bigint IS NOT NULL THEN 'Pending project policy revision ' || (a.details->>'pending_policy_revision') || ' requires checkpoint and policy_acknowledge.'
                   ELSE 'Active implementation claim held by your session.'
               END,
               'next_action', CASE
                   WHEN a.authorization_generation::bigint IS DISTINCT FROM $3
                     OR a.details->>'returned_from_review_id' IS NOT NULL THEN
                       jsonb_build_object('tool', 'work_resume', 'kind', 'read', 'arguments', jsonb_build_object('project_id', a.project_id::text, 'task_id', t.id::text, 'attempt_id', a.id::text))
                   WHEN (a.details->>'pending_policy_revision')::bigint IS NOT NULL THEN
                       jsonb_build_object('tool', 'work_checkpoint', 'kind', 'command', 'arguments', jsonb_build_object('project_id', a.project_id::text, 'attempt_id', a.id::text, 'expected_revision', a.revision::bigint))
                   ELSE
                       jsonb_build_object('tool', 'task_context', 'kind', 'read', 'arguments', jsonb_build_object('project_id', a.project_id::text, 'task_id', t.id::text))
               END
           ) AS item
    FROM checklist.attempts a
    JOIN checklist.tickets t ON t.project_id = a.project_id AND t.id = a.task_id
    WHERE a.session_id = $1 AND a.state = 'active' AND a.phase <> 'review'
      AND a.project_id = ANY($2::text[]) AND NOT t.purged
      AND ($5::int4 IS NULL OR (
          (CASE COALESCE(t.priority, 'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
                WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END)::int4,
          a.started_at, a.id
      ) > ($5, $6, $7))
    ORDER BY prio ASC, a.started_at ASC, a.id ASC
    LIMIT $4
  )
  UNION ALL
  (
    SELECT true AS is_review,
           (CASE COALESCE(t.priority, 'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
                 WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END)::int4 AS prio,
           a.started_at,
           a.id::text AS attempt_id,
           jsonb_build_object(
               'claim_state', CASE
                   WHEN a.authorization_generation::bigint IS DISTINCT FROM $3 THEN 'changed_generation'
                   ELSE 'active_review'
               END,
               'project_id', a.project_id::text,
               'task_id', t.id::text,
               'key', t.key,
               'title', t.title,
               'task_revision', t.revision::bigint,
               'priority', COALESCE(t.priority, 'normal'),
               'attempt_id', a.id::text,
               'attempt_revision', a.revision::bigint,
               'phase', a.phase,
               'progress', COALESCE(a.details->>'progress', ''),
               'waiting_for_resource', a.details->>'waiting_for_resource',
               'pending_policy_revision', (a.details->>'pending_policy_revision')::bigint,
               'review_request_id', a.review_request_id::text,
               'target_manifest_id', a.manifest_id::text,
               'gate', a.gate,
               'responsible_role', 'reviewer',
               'reason', CASE
                   WHEN a.authorization_generation::bigint IS DISTINCT FROM $3 THEN 'Session authorization generation changed; inspect work_resume before mutating.'
                   WHEN (a.details->>'pending_policy_revision')::bigint IS NOT NULL THEN 'Pending project policy revision ' || (a.details->>'pending_policy_revision') || ' requires checkpoint and policy_acknowledge.'
                   ELSE 'Active review claim awaiting verdict.'
               END,
               'next_action', CASE
                   WHEN a.authorization_generation::bigint IS DISTINCT FROM $3 THEN
                       jsonb_build_object('tool', 'work_resume', 'kind', 'read', 'arguments', jsonb_build_object('project_id', a.project_id::text, 'task_id', t.id::text, 'attempt_id', a.id::text))
                   WHEN (a.details->>'pending_policy_revision')::bigint IS NOT NULL THEN
                       jsonb_build_object('tool', 'work_checkpoint', 'kind', 'command', 'arguments', jsonb_build_object('project_id', a.project_id::text, 'attempt_id', a.id::text, 'expected_revision', a.revision::bigint))
                   ELSE
                       jsonb_build_object('tool', 'review_context', 'kind', 'read', 'arguments', jsonb_build_object('project_id', a.project_id::text, 'task_id', t.id::text, 'review_request_id', a.review_request_id::text, 'target_manifest_id', a.manifest_id::text, 'gate', a.gate))
               END
           ) AS item
    FROM checklist.attempts a
    JOIN checklist.tickets t ON t.project_id = a.project_id AND t.id = a.task_id
    WHERE a.session_id = $1 AND a.state = 'active' AND a.phase = 'review'
      AND a.project_id = ANY($2::text[]) AND NOT t.purged
      AND ($8::int4 IS NULL OR (
          (CASE COALESCE(t.priority, 'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
                WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END)::int4,
          a.started_at, a.id
      ) > ($8, $9, $10))
    ORDER BY prio ASC, a.started_at ASC, a.id ASC
    LIMIT $4
  )
) active_split
