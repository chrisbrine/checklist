jsonb_build_object(
  'id', t.id, 'project_id', t.project_id, 'key', t.key, 'title', t.title,
  'revision', t.revision::text, 'status_id', s.id, 'status_name', s.name,
  'status_category', checklist.ticket_counter_category(t.readiness, s.category),
  'kind', t.kind, 'readiness', t.readiness, 'priority', t.priority,
  'epic_id', t.epic_id, 'triage_id', m.triage_id, 'archived', t.archived,
  'updated_at', t.updated_at, 'order', t.sort_order::text,
  'planned_assignee', CASE
    WHEN t.assigned_owner THEN 'Owner'
    WHEN plan.id IS NOT NULL THEN COALESCE(plan.details->>'label', 'Agent')
    ELSE t.details->'planned_assignee'->>'label' END,
  'actual_assignee', CASE
    WHEN a.id IS NOT NULL AND a.session_id IS NULL
         AND (a.principal IS NOT NULL OR a.details->>'origin' = 'owner_verified') THEN 'You'
    WHEN worker.id IS NOT NULL THEN COALESCE(worker.details->>'label', 'Agent') END,
  'waiting_for_resource', left(live.wait, 200),
  'active_progress', left(live.progress, 200),
  'active_progress_truncated', length(live.progress) > 200,
  'tags', COALESCE(tags.list, '[]'::jsonb),
  'trashed', t.trashed,
  'status_reason', CASE
    WHEN t.trashed THEN COALESCE(nullif(btrim(t.details->>'trash_reason'), ''), sr.text, legacy_sr.text)
    ELSE COALESCE(sr.text, legacy_sr.text) END,
  'waits_for', prereqs.waits_for,
  'waits_count', CASE WHEN NOT t.trashed THEN COALESCE(prereqs.waits_count, 0)::text END,
  'waits_ids', CASE WHEN NOT t.trashed THEN COALESCE(prereqs.waits_ids, '[]'::jsonb) END,
  'waits_more', CASE WHEN NOT t.trashed THEN COALESCE(prereqs.waits_more, false) END,
  'request_count', CASE WHEN NOT t.trashed AND t.project_id = ANY($3::text[]) THEN (
    SELECT count(*)::text
    FROM checklist.human_requests r
    CROSS JOIN (SELECT $4::boolean AS owner) scope
    WHERE r.project_id = t.project_id
      AND r.task_id = t.id
      AND NOT p.archived
      AND r.state IN ('pending', 'open')
      AND NOT r.owner_snoozed
      AND (
