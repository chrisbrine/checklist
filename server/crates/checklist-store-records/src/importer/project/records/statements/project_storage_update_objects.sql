UPDATE checklist.objects o SET retain_until=t.closed_at + make_interval(days=>p.closed_days)
FROM checklist.tickets t JOIN checklist.projects p ON p.id=t.project_id
LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
WHERE o.project_id=t.project_id AND o.ticket_id=t.id AND o.bucket_role='managed'
  AND t.closed_at IS NOT NULL AND (t.purged OR s.category IN ('done','completed','canceled','cancelled'))
