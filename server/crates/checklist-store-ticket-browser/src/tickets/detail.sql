SELECT jsonb_build_object(
  'brief', COALESCE(t.brief, ''),
  'acceptance', COALESCE((SELECT jsonb_agg(jsonb_build_object(
     'id', COALESCE(item->>'id', n::text),
     'text', COALESCE(item->>'text', item->>'title', item->>'description',
       CASE WHEN jsonb_typeof(item) = 'string' THEN item #>> '{}' END, '')) ORDER BY n)
     FROM jsonb_array_elements(CASE WHEN jsonb_typeof(t.details->'acceptance') = 'array'
          THEN t.details->'acceptance' ELSE '[]'::jsonb END) WITH ORDINALITY a(item, n)), '[]'::jsonb),
  'evidence', CASE WHEN NOT t.trashed AND m.id IS NOT NULL THEN jsonb_build_object(
    'manifest_id', m.id, 'sha256', encode(m.digest, 'hex'),
    'acceptance_revision', m.acceptance_revision::text) END,
  'acceptance_revision', COALESCE((t.details->>'acceptance_revision')::bigint, 1)::text,
  'status_reason', CASE
    WHEN t.trashed AND nullif(btrim(t.details->>'trash_reason'), '') IS NOT NULL THEN jsonb_build_object(
      'text', btrim(t.details->>'trash_reason'),
      'actor', NULL,
      'at', CASE WHEN pg_input_is_valid(t.details->>'trashed_at', 'timestamptz')
                 THEN to_jsonb((t.details->>'trashed_at')::timestamptz) #>> '{}' END)
    WHEN sr.text IS NOT NULL THEN jsonb_build_object('text', sr.text, 'actor', sr.actor, 'at', sr.at)
    WHEN jsonb_typeof(t.details->'status_reason') = 'object'
         AND nullif(btrim(t.details->'status_reason'->>'text'), '') IS NOT NULL THEN jsonb_build_object(
      'text', btrim(t.details->'status_reason'->>'text'),
      'actor', nullif(btrim(COALESCE(t.details->'status_reason'->>'actor_display',
                 CASE WHEN $3::boolean THEN t.details->'status_reason'->>'actor' END)), ''),
      'at', CASE WHEN pg_input_is_valid(t.details->'status_reason'->>'at', 'timestamptz')
                 THEN to_jsonb((t.details->'status_reason'->>'at')::timestamptz) #>> '{}' END)
    WHEN jsonb_typeof(t.details->'status_reason') = 'string'
         AND nullif(btrim(t.details->>'status_reason'), '') IS NOT NULL THEN jsonb_build_object(
      'text', btrim(t.details->>'status_reason'), 'actor', NULL, 'at', NULL)
  END,
  'earlier_keys', CASE WHEN NOT t.trashed THEN COALESCE((
    SELECT jsonb_agg(alias_key ORDER BY ord)
    FROM (
      SELECT DISTINCT ON (alias_key) alias_key, ord
      FROM (
        SELECT COALESCE(nullif(btrim(w.details->>'alias'), ''), nullif(btrim(w.details->>'key'), '')) AS alias_key,
               row_number() OVER (ORDER BY w.created_at NULLS FIRST, w.id) AS ord
        FROM checklist.workflow_records w
        WHERE w.project_id = t.project_id AND w.task_id = t.id AND w.family = 'task_alias'
      ) raw_keys
      WHERE alias_key IS NOT NULL
      ORDER BY alias_key, ord
      LIMIT 100
    ) deduped
  ), '[]'::jsonb) ELSE '[]'::jsonb END,
  'pending_rules', CASE WHEN NOT t.trashed THEN COALESCE(
    CASE WHEN jsonb_typeof(aa.details->'pending_policy_revision') = 'number'
              AND (aa.details->>'pending_policy_revision') ~ '^[1-9][0-9]*$'
         THEN aa.details->>'pending_policy_revision' END,
    CASE WHEN jsonb_typeof(t.details->'pending_policy_revision') = 'number'
              AND (t.details->>'pending_policy_revision') ~ '^[1-9][0-9]*$'
         THEN t.details->>'pending_policy_revision' END
  ) END,
  'project_policy', COALESCE(p.details->'policy', '{}'::jsonb),
  'policy_revision', p.policy_revision::bigint,
  'ticket_kind', COALESCE(t.kind, 'work'),
  'trashed', t.trashed
)
FROM checklist.tickets t
JOIN checklist.projects p ON p.id = t.project_id
JOIN checklist.statuses s ON (s.project_id, s.id) = (t.project_id, t.status_id)
LEFT JOIN checklist.manifests m
  ON (m.project_id, m.task_id, m.id) = (t.project_id, t.id, t.current_manifest_id)
LEFT JOIN checklist.attempts aa
  ON (aa.project_id, aa.task_id, aa.id) = (t.project_id, t.id, t.active_attempt_id) AND aa.state = 'active'
LEFT JOIN LATERAL (
  SELECT nullif(btrim(t.status_reason->>'text'), '') AS text,
         CASE WHEN (t.status_reason->'owner_proof') = 'true'::jsonb THEN 'Owner'
              ELSE COALESCE(nullif(btrim(t.status_reason->>'actor_display'), ''),
                            CASE WHEN $3::boolean THEN nullif(btrim(t.status_reason->>'actor'), '') END) END AS actor,
         t.status_reason->>'at' AS at
  WHERE t.status_reason IS NOT NULL
    AND (t.status_reason->>'at')::timestamptz >= COALESCE(t.created_at, '-infinity'::timestamptz)
    AND CASE
      WHEN (t.status_reason->'has_to_status_id') = 'true'::jsonb THEN t.status_reason->>'to_status_id' = t.status_id
      WHEN t.status_reason->>'kind' = 'work_released' THEN s.category IN ('queued', 'review')
      ELSE true END
) sr ON true
WHERE t.project_id = $1 AND t.id = $2 AND NOT t.purged
