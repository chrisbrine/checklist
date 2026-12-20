-- The next closed ticket after the keyset that has an object clear_object_reason_v2
-- would clear now (CL-772, CL-778). Reasons are set-based like schedule.sql; LEFT JOIN
-- statuses matches schedule.sql and journal.rs so purged tickets with NULL status and
-- non-NULL closed_at count as closed. Keep each branch equal to the functions and to
-- schedule.sql; the cleanup worker rechecks every item with clear_object_reason_v2.
SELECT t.project_id::text,t.id::text,statement_timestamp()
FROM checklist.tickets t LEFT JOIN checklist.statuses s
  ON (s.project_id,s.id)=(t.project_id,t.status_id)
JOIN checklist.projects p ON p.id=t.project_id AND NOT p.archived
WHERE ($1::text IS NULL OR (t.project_id,t.id)>($1,$2)) AND t.closed_at IS NOT NULL
  AND (t.purged OR s.category IN ('done','completed','canceled','cancelled'))
  -- reference_unproved
  AND EXISTS (SELECT FROM checklist.epic_reference_fence WHERE singleton AND index_ready)
  AND NOT EXISTS (SELECT FROM checklist.epic_unproven_sources)
  -- ticket_work_pending. OFFSET 0 keeps one index probe per closed ticket on each
  -- (project_id,task_id) table instead of a join that scans it.
  AND t.active_attempt_id IS NULL AND t.details->>'active_verification_request_id' IS NULL
  AND NOT EXISTS (
      SELECT FROM checklist.attempts a WHERE (a.project_id,a.task_id)=(t.project_id,t.id)
        AND a.state='active'
      OFFSET 0
  ) AND NOT EXISTS (
      SELECT FROM checklist.review_requests r WHERE (r.project_id,r.task_id)=(t.project_id,t.id)
        AND r.state NOT IN ('pass','reject','passed','rejected','closed','canceled','cancelled',
            'superseded','resolved','waived','returned','evidence_missing','not_run','blocked')
      OFFSET 0
  ) AND NOT EXISTS (
      SELECT FROM checklist.workflow_records w WHERE (w.project_id=t.project_id OR w.project_id IS NULL)
        AND w.family='source_execution' AND COALESCE(w.task_id,w.details->>'task_id')=t.id
        AND (COALESCE(w.state,w.details->>'state') IN ('queued','running','interrupted','unknown')
             OR w.details->'process_stop_unverified'='true'::jsonb)
  ) AND NOT EXISTS (
      SELECT FROM checklist.human_requests h WHERE (h.project_id,h.task_id)=(t.project_id,t.id)
        AND h.state NOT IN ('answered','canceled','cancelled','superseded','resolved')
      OFFSET 0
  )
  AND EXISTS (
      -- The costly retained_reference and backup probes run only for objects that no
      -- earlier branch holds. OFFSET 0 keeps the planner from moving them first.
      SELECT FROM (
          -- unavailable and not_due
          SELECT o.id,o.object_key,o.object_series_id,o.project_id,o.ticket_id,o.size,o.sha256
          FROM checklist.objects o WHERE (o.project_id,o.ticket_id)=(t.project_id,t.id)
            AND o.bucket_role='managed' AND o.state='available' AND o.retain_until<=statement_timestamp()
            -- active_hold
            AND NOT o.hold AND NOT EXISTS (
                SELECT FROM checklist.storage_holds h WHERE h.object_id=o.id AND h.state='active'
                  AND (h.expires_at IS NULL OR h.expires_at>statement_timestamp())
            ) AND NOT EXISTS (
                SELECT FROM checklist.object_references r
                JOIN checklist.storage_holds h ON (h.project_id,h.attachment_id)=(r.project_id,r.ref_id)
                WHERE r.object_id=o.id AND r.active AND r.ref_kind='attachment' AND h.state='active'
                  AND (h.expires_at IS NULL OR h.expires_at>statement_timestamp())
            )
            -- active_reader
            AND NOT EXISTS (
                SELECT FROM checklist.transfer_grants g WHERE g.object_id=o.id AND g.method='GET'
                  AND (g.expires_at>statement_timestamp() OR EXISTS (
                      SELECT FROM checklist.transfer_admissions a WHERE a.grant_id=g.id
                        AND a.finished_at IS NULL AND a.deadline>statement_timestamp()))
            )
            -- active_reference
            AND NOT EXISTS (
                SELECT FROM checklist.object_references r WHERE r.object_id=o.id AND r.active
                  AND NOT (r.ref_kind='object_series' AND r.representation='current'
                           AND r.ref_id=o.object_series_id::text
                           AND r.project_id IS NOT DISTINCT FROM o.project_id
                           AND r.ticket_id IS NOT DISTINCT FROM o.ticket_id)
            )
          OFFSET 0
      ) o
      -- retained_reference
      WHERE NOT EXISTS (
          SELECT FROM (VALUES (o.id::text),(o.object_key)) named(target)
          JOIN checklist.epic_incoming_refs e ON e.target=named.target AND e.source_kind='record'
          WHERE e.source_id<>checklist.epic_reference_source_id('objects','record',jsonb_build_object('id',o.id))
            AND NOT EXISTS (
                SELECT FROM checklist.storage_holds h WHERE h.object_id=o.id
                  AND e.source_id=checklist.epic_reference_source_id('storage_holds','record',to_jsonb(h))
            )
            AND NOT EXISTS (
                SELECT FROM checklist.object_references r WHERE r.object_id=o.id
                  AND ((r.ref_kind='object_series' AND r.representation='current'
                        AND r.ref_id=o.object_series_id::text
                        AND r.project_id IS NOT DISTINCT FROM o.project_id
                        AND r.ticket_id IS NOT DISTINCT FROM o.ticket_id) OR NOT r.active)
                  AND e.source_id=checklist.epic_reference_source_id('object_references','record',to_jsonb(r))
            )
      )
      -- backup_required, then _v2's sealed incremental proof
      AND (EXISTS (
          -- OFFSET 0 keeps one index probe per object. Without it PostgreSQL 19 may
          -- hash every cleanup generation's backup proof rows in memory.
          SELECT FROM checklist.backup_objects b JOIN checklist.cleanup_backup_generations g ON g.id=b.backup_id
          JOIN checklist.backup_generations generation ON generation.id=g.id
          JOIN checklist.objects m ON m.id=generation.manifest_object
          WHERE b.object_id=o.id AND (b.size,b.sha256)=(o.size,o.sha256)
            AND b.provider_version IS NULL AND m.bucket_role='operator_recovery'
            AND m.state='available' AND m.sha256=generation.manifest_sha256
          OFFSET 0
      ) OR checklist.object_sealed_backup_exists(o.id,o.size,o.sha256))
  )
  -- active storage_jobs: indexed probes (CL-778)
  AND NOT EXISTS (SELECT FROM checklist.storage_jobs j WHERE j.project_id=t.project_id
    AND j.state IN ('queued','running') AND j.task_id=t.id OFFSET 0)
  AND NOT EXISTS (SELECT FROM checklist.storage_jobs j WHERE j.project_id=t.project_id
    AND j.state IN ('queued','running') AND j.kind='object_clear_schedule'
    AND j.details->>'automatic_ticket_id'=t.id OFFSET 0)
ORDER BY t.project_id,t.id LIMIT 1
