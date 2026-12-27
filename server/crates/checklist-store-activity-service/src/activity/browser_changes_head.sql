SELECT e.seq, COALESCE(e.project_id::text, '') AS project_id, classes.projections,
       CASE e.entity_kind
         WHEN 'task' THEN CASE WHEN EXISTS (
           SELECT 1 FROM checklist.tickets t
           WHERE (t.project_id, t.id) = (e.project_id, e.entity_id) AND NOT t.purged
         ) THEN ARRAY[e.entity_id::text] END
         WHEN 'ticket' THEN CASE WHEN EXISTS (
           SELECT 1 FROM checklist.tickets t
           WHERE (t.project_id, t.id) = (e.project_id, e.entity_id) AND NOT t.purged
         ) THEN ARRAY[e.entity_id::text] END
         WHEN 'request' THEN CASE WHEN e.project_id = ANY($5::text[]) AND e.project_id = ANY($8::text[]) THEN (
           SELECT ARRAY[r.task_id::text] FROM checklist.human_requests r
           JOIN checklist.tickets t ON (t.project_id, t.id) = (r.project_id, r.task_id)
           WHERE (r.project_id, r.id) = (e.project_id, e.entity_id)
             AND r.task_id IS NOT NULL AND NOT t.trashed AND NOT t.purged
             AND COALESCE(r.details->>'kind', r.form->>'kind', '')
                 NOT IN ('backup', 'recovery', 'owner_admission', 'configuration')
         ) END
         WHEN 'human_request' THEN CASE WHEN e.project_id = ANY($5::text[]) AND e.project_id = ANY($8::text[]) THEN (
           SELECT ARRAY[r.task_id::text] FROM checklist.human_requests r
           JOIN checklist.tickets t ON (t.project_id, t.id) = (r.project_id, r.task_id)
           WHERE (r.project_id, r.id) = (e.project_id, e.entity_id)
             AND r.task_id IS NOT NULL AND NOT t.trashed AND NOT t.purged
             AND COALESCE(r.details->>'kind', r.form->>'kind', '')
                 NOT IN ('backup', 'recovery', 'owner_admission', 'configuration')
         ) END
         WHEN 'attachment' THEN (
           SELECT ARRAY[a.task_id::text] FROM checklist.attachments a
           JOIN checklist.tickets t ON (t.project_id, t.id) = (a.project_id, a.task_id)
           WHERE (a.project_id, a.id) = (e.project_id, e.entity_id) AND NOT t.purged
         )
         WHEN 'object' THEN (
           SELECT ARRAY[o.ticket_id::text] FROM checklist.objects o
           JOIN checklist.tickets t ON (t.project_id, t.id) = (o.project_id, o.ticket_id)
           WHERE o.project_id = e.project_id AND o.ticket_id IS NOT NULL AND NOT t.purged
             AND pg_input_is_valid(e.entity_id, 'uuid') AND o.id = e.entity_id::uuid
         )
         WHEN 'attempt' THEN (
           SELECT ARRAY[a.task_id::text] FROM checklist.attempts a
           JOIN checklist.tickets t ON (t.project_id, t.id) = (a.project_id, a.task_id)
           WHERE (a.project_id, a.id) = (e.project_id, e.entity_id) AND NOT t.purged
         )
         WHEN 'review' THEN (
           SELECT ARRAY[v.task_id::text] FROM checklist.reviews v
           JOIN checklist.tickets t ON (t.project_id, t.id) = (v.project_id, v.task_id)
           WHERE (v.project_id, v.id) = (e.project_id, e.entity_id) AND NOT t.purged
         )
         WHEN 'review_request' THEN (
           SELECT ARRAY[q.task_id::text] FROM checklist.review_requests q
           JOIN checklist.tickets t ON (t.project_id, t.id) = (q.project_id, q.task_id)
           WHERE (q.project_id, q.id) = (e.project_id, e.entity_id) AND NOT t.purged
         )
         WHEN 'finding' THEN (
           SELECT ARRAY[f.task_id::text] FROM checklist.findings f
           JOIN checklist.tickets t ON (t.project_id, t.id) = (f.project_id, f.task_id)
           WHERE (f.project_id, f.id) = (e.project_id, e.entity_id) AND NOT t.purged
         )
         WHEN 'manifest' THEN (
           SELECT ARRAY[m.task_id::text] FROM checklist.manifests m
           JOIN checklist.tickets t ON (t.project_id, t.id) = (m.project_id, m.task_id)
           WHERE (m.project_id, m.id) = (e.project_id, e.entity_id) AND NOT t.purged
         )
         WHEN 'relation' THEN (
           SELECT array_agg(DISTINCT t.id::text ORDER BY t.id::text)
           FROM checklist.relations r
           JOIN checklist.tickets t
             ON t.project_id = r.project_id AND t.id IN (r.source_task_id, r.target_task_id)
           WHERE (r.project_id, r.id) = (e.project_id, e.entity_id)
             AND NOT t.trashed AND NOT t.purged
         )
         WHEN 'batch' THEN (
           SELECT CASE WHEN count(*) <= 50 THEN array_agg(task_id ORDER BY task_id) END
           FROM (
             SELECT DISTINCT bm.task_id::text AS task_id
             FROM checklist.batch_members bm
             JOIN checklist.tickets t ON (t.project_id, t.id) = (bm.project_id, bm.task_id)
             WHERE bm.project_id = e.project_id AND bm.batch_id = e.entity_id AND NOT t.purged
             LIMIT 51
           ) members
         )
       END AS ticket_ids,
       CASE WHEN e.entity_kind IN ('task', 'ticket') THEN e.entity_revision END AS entity_revision
FROM checklist.events e CROSS JOIN LATERAL (
  SELECT array_agg(name ORDER BY ordinal) AS projections FROM (VALUES
    (1, 'projects', e.project_id = ANY($4::text[]) AND e.entity_kind IN ('project', 'project_settings')),
    (2, 'tickets',
      (e.project_id = ANY($5::text[]) AND e.entity_kind IN (
        'task','ticket','status','tag','taxonomy','triage','epic','group',
        'policy','project','project_settings','session','import_receipt','integration',
        'attachment','object','attempt','review','review_request','manifest','finding','relation','batch'))
      OR (e.project_id = ANY($5::text[]) AND e.project_id = ANY($8::text[])
          AND e.entity_kind IN ('request','human_request'))
      OR (e.project_id = ANY($7::text[]) AND e.entity_kind IN (
        'task','ticket','attachment','object','attempt','review','review_request','manifest','finding','relation','batch'))),
    (3, 'triages', e.project_id = ANY($5::text[]) AND (
      e.entity_kind IN ('triage','group','status','tag','taxonomy','batch','import_receipt')
      OR (e.entity_kind IN ('task','ticket') AND EXISTS (
        SELECT FROM checklist.triage_memberships tm
        WHERE tm.project_id = e.project_id AND tm.task_id = e.entity_id)))),
    (4, 'epics', e.project_id = ANY($6::text[]) AND e.entity_kind IN ('task','ticket','epic','group','triage','import_receipt')),
    (5, 'policy', e.project_id = ANY($4::text[]) AND e.entity_kind IN ('policy','project','project_settings')),
    (6, 'taxonomy', e.project_id = ANY($4::text[]) AND e.entity_kind IN ('status','tag','taxonomy')),
    (7, 'needs_you', e.project_id = ANY($8::text[]) AND (
      e.entity_kind IN ('request','human_request','media_round','media_item','task','ticket')
      OR (e.entity_kind IN ('delivery','message','attachment','object','review','review_request','manifest','finding') AND 
