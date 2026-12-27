)
), dup_chain AS (
  WITH RECURSIVE route(id, next_id, depth) AS (
    SELECT t.id, t.details->>'duplicate_of_task_id', 0
    FROM target t
    WHERE NOT t.trashed
      AND COALESCE(t.details->>'disposition', 'open') = 'superseded'
      AND t.details->>'duplicate_of_task_id' IS NOT NULL
    UNION ALL
    SELECT n.id, n.details->>'duplicate_of_task_id', r.depth + 1
    FROM route r
    JOIN checklist.tickets n ON n.project_id = $1 AND n.id = r.next_id
    WHERE r.next_id IS NOT NULL AND r.depth < 32 AND n.id <> r.id
  )
  SELECT ct.id, ct.project_id, ct.key, ct.title,
         COALESCE(cs.name, 'Unknown') AS status_name,
         checklist.ticket_counter_category(ct.readiness, cs.category) AS status_category
  FROM route r
  JOIN checklist.tickets ct ON ct.project_id = $1 AND ct.id = r.id
  LEFT JOIN checklist.statuses cs ON (cs.project_id, cs.id) = (ct.project_id, ct.status_id)
  WHERE r.next_id IS NULL AND r.depth > 0 AND NOT ct.trashed AND NOT ct.purged
  LIMIT 1
), prereqs AS (
  SELECT r.id AS rel_id, pt.id AS pt_id, pt.key AS pt_key, pt.title AS pt_title,
         COALESCE(ps.name, 'Unknown') AS ps_name,
         checklist.ticket_counter_category(pt.readiness, ps.category) AS ps_cat,
         (r.state <> 'unresolved' AND pt.id IS NOT NULL AND NOT pt.purged AND NOT pt.trashed) AS visible,
         (r.state <> 'unresolved' AND pt.id IS NOT NULL AND NOT pt.purged AND NOT pt.trashed
          AND COALESCE(pt.details->>'disposition', 'open') <> 'superseded'
          AND ps.category IN ('done', 'completed')) AS satisfied
  FROM target t
  JOIN checklist.relations r ON r.project_id = t.project_id AND r.source_task_id = t.id
  LEFT JOIN checklist.tickets pt
    ON (pt.project_id, pt.id) = (r.project_id, r.target_task_id) AND r.state <> 'unresolved'
  LEFT JOIN checklist.statuses ps ON (ps.project_id, ps.id) = (pt.project_id, pt.status_id)
  WHERE NOT t.trashed AND r.relation = 'depends_on' AND COALESCE(r.required, true) AND r.state <> 'removed'
), cur_manifest AS (
  SELECT m.id, m.acceptance_revision,
         CASE WHEN jsonb_typeof(m.details->'required_gates') = 'array'
              THEN m.details->'required_gates' END AS required_gates
  FROM target t
  JOIN checklist.manifests m
    ON (m.project_id, m.task_id, m.id) = (t.project_id, t.id, t.current_manifest_id)
  WHERE NOT t.trashed
), latest_gate_reqs AS (
  SELECT DISTINCT ON (q.gate) q.id, q.gate, q.state, q.closed_at, q.details,
         v.verdict,
         (q.state = 'pass' AND v.verdict = 'pass'
          AND (q.gate <> 'human_approval' OR EXISTS (
            SELECT 1 FROM checklist.request_responses rsp
            JOIN checklist.owner_proofs proof ON proof.challenge_id = rsp.proof_id
            JOIN checklist.human_requests h ON (h.project_id, h.id) = (rsp.project_id, rsp.request_id)
            WHERE h.project_id = $1 AND h.task_id = $2 AND h.target_manifest_id = cm.id
              AND h.id = v.details->>'human_request_id'
              AND rsp.id = v.details->>'human_response_id'
              AND rsp.origin = 'owner_verified'
              AND proof.action = 'human_request_answer'
              AND proof.principal = v.actor
              AND pg_input_is_valid(v.details->>'owner_proof_id', 'uuid')
              AND proof.challenge_id = (v.details->>'owner_proof_id')::uuid
          ))) AS accepted_pass
  FROM cur_manifest cm
  JOIN checklist.review_requests q
    ON q.project_id = $1 AND q.task_id = $2 AND q.manifest_id = cm.id
  LEFT JOIN LATERAL (
    SELECT rv.id, rv.verdict, rv.actor, rv.details
    FROM checklist.reviews rv
    WHERE (rv.project_id, rv.task_id, rv.review_request_id) = (q.project_id, q.task_id, q.id)
    ORDER BY rv.created_at DESC, rv.id DESC
    LIMIT 1
  ) v ON true
  ORDER BY q.gate, q.created_at DESC, q.id DESC
), active_holder AS (
  SELECT jsonb_build_object(
    'name', CASE WHEN a.session_id IS NULL AND (a.principal IS NOT NULL OR a.details->>'origin' = 'owner_verified')
                 THEN 'You'
                 ELSE COALESCE(nullif(btrim(worker.details->>'label'), ''),
                               nullif(btrim(a.details->>'actor_display'), '')) END,
    'is_owner', COALESCE(a.session_id IS NULL AND (a.principal IS NOT NULL OR a.details->>'origin' = 'owner_verified'), false),
    'phase', a.phase,
    'last_sign_at', to_jsonb(sig.last_sign_at) #>> '{}',
    'quiet_after', CASE
      WHEN NOT t.trashed AND NOT t.archived AND NOT t.project_archived
           AND COALESCE((t.health_settings->>'enabled')::boolean, true)
           AND NOT COALESCE((t.details->'work_health'->>'withheld')::boolean, false)
           AND sig.last_sign_at IS NOT NULL
      THEN to_jsonb(sig.last_sign_at + make_interval(
             mins => GREATEST(1, COALESCE((t.health_settings->>'inactivity_minutes')::int, 20)))) #>> '{}'
      END,
    'waiting', left(nullif(btrim(regexp_replace(a.details->>'waiting_for_resource', '\s+', ' ', 'g')), ''), 200),
    'progress', left(nullif(btrim(regexp_replace(a.details->>'progress', '\s+', ' ', 'g')), ''), 200)
  ) AS holder
  FROM target t
  JOIN checklist.attempts a
    ON (a.project_id, a.task_id, a.id) = (t.project_id, t.id, t.active_attempt_id) AND a.state = 'active'
  LEFT JOIN checklist.sessions worker ON worker.id = a.session_id
  CROSS JOIN LATERAL (
    SELECT COALESCE(
      a.health_progress_at,
      CASE WHEN pg_input_is_valid(a.details->>'last_checkpoint', 'timestamptz')
           THEN (a.details->>'last_checkpoint')::timestamptz END,
      a.started_at
    ) AS last_sign_at
  ) sig
  WHERE NOT t.trashed
)
SELECT jsonb_build_object(
  'as_of', to_jsonb(transaction_timestamp()) #>> '{}',
  'project_archived', t.project_archived,
  'trashed', t.trashed,
  'archived', t.archived,
  'raw_category', COALESCE(t.raw_category, 'unknown'),
  'readiness', COALESCE(t.readiness, 'draft'),
  'has_brief', length(btrim(COALESCE(t.brief, ''))) > 0,
  'disposition', COALESCE(t.details->>'disposition', 'open'),
  'archived_at', CASE WHEN pg_input_is_valid(t.details->>'archived_at', 'timestamptz')
                      THEN to_jsonb((t.details->>'archived_at')::timestamptz) #>> '{}' END,
  'closed_at', to_jsonb(t.closed_at) #>> '{}',
  'completed_at', CASE WHEN pg_input_is_valid(t.details->>'completed_at', 'timestamptz')
                       THEN to_jsonb((t.details->>'completed_at')::timestamptz) #>> '{}' END,
  'updated_at', to_jsonb(t.updated_at) #>> '{}',
  'is_human_assigned', COALESCE(t.assigned_owner OR t.details->>'planned_assignee' = 'human'
                        OR t.details#>>'{planned_assignee,kind}' = 'human', false),
  'has_active_verification', COALESCE(t.details->'active_verification_request_id' IS NOT NULL
                              AND t.details->'active_verification_request_id' <> 'null'::jsonb, false),
  'release_hold', CASE WHEN NOT t.trashed AND jsonb_typeof(t.details->'release_hold') = 'object'
                       THEN nullif(btrim(t.details->'release_hold'->>'release_set'), '') END,
  'ticket_kind', COALESCE(t.kind, 'work'),
  'project_policy', t.project_policy,
  'owner_requests', CASE WHEN $3::boolean THEN (SELECT count(*)::bigint FROM open_reqs) END,
  'first_request_id', CASE WHEN $3::boolean THEN (SELECT id::text FROM open_reqs ORDER BY created_at DESC, id LIMIT 1) END,
  'canonical', (SELECT jsonb_build_object('id', id, 'project_id', project_id, 'key', key,
                 'title', title, 'status_name', status_name, 'status_category', status_category) FROM dup_chain),
  'waits_for', (SELECT jsonb_build_object('id', pt_id, 'project_id', t.project_id, 'key', pt_key,
                 'title', pt_title, 'status_name', ps_name, 'status_category', ps_cat)
                FROM prereqs WHERE visible AND NOT satisfied
                ORDER BY pt_key COLLATE checklist.ticket_label_order, pt_id LIMIT 1),
  'waits_count', (SELECT count(*)::bigint FROM prereqs WHERE NOT satisfied),
  'holder', (SELECT holder FROM active_holder),
  'manifest_matches', EXISTS(SELECT 1 FROM cur_manifest cm WHERE cm.acceptance_revision = t.acc_rev),
  'manifest_gates', (SELECT cm.required_gates FROM cur_manifest cm WHERE cm.acceptance_revision = t.acc_rev),
  'gate_states', COALESCE((SELECT jsonb_agg(jsonb_build_object(
      'gate', gate, 'state', state, 'verdict', verdict,
      'closed', closed_at IS NOT NULL, 'accepted_pass', COALESCE(accepted_pass, false)))
    FROM latest_gate_reqs), '[]'::jsonb),
  'has_active_source_exec', (NOT t.trashed AND EXISTS(
    SELECT 1 FROM checklist.workflow_records w
    WHERE w.project_id = t.project_id AND w.task_id = t.id AND w.family = 'source_execution'
      AND (w.state IN ('queued', 'running', 'interrupted')
           OR w.details->'process_stop_unverified' = 'true'::jsonb))),
  'has_blocking_request', (NOT t.trashed AND EXISTS(
    SELECT 1 FROM checklist.human_requests r
    WHERE r.project_id = t.project_id AND r.task_id = t.id AND r.blocking
      AND r.state NOT IN ('answered', 'resolved', 'canceled', 'cancelled', 'superseded'))),
  'has_unresolved_direction', (NOT t.trashed AND EXISTS(
    SELECT 1 FROM checklist.messages dm
    WHERE dm.project_id = t.project_id AND dm.task_id = t.id
      AND dm.origin = 'owner_verified' AND dm.requires_action
      AND NOT COALESCE((dm.details->>'retracted')::boolean, false)
      AND NOT EXISTS(SELECT 1 FROM checklist.direction_dispositions dd
                     WHERE (dd.project_id, dd.task_id, dd.direction_id) = (dm.project_id, dm.task_id, dm.id)))),
  'has_blocking_finding', (NOT t.trashed AND EXISTS(
    SELECT 1 FROM checklist.findings f
    WHERE f.project_id = t.project_id AND f.task_id = t.id
      AND f.state = 'open' AND f.severity <> 'advice')),
  'done_status_exists', EXISTS(
    SELECT 1 FROM checklist.statuses ds
    WHERE ds.project_id = t.project_id AND ds.category = 'done' AND NOT ds.retired)
)
FROM target t
