-- Paged batch members with live TicketRef (null if trashed/purged) and outcome state (CL-921).
-- $1 project_id, $2 batch_id, $3 batch_digest_hex, $4 batch_phase, $5 limit+1, $6 offset.
SELECT t.id::text AS ticket_id,
       t.key::text AS ticket_key,
       t.title AS ticket_title,
       st.name AS ticket_status_name,
       st.category AS ticket_status_category,
       COALESCE(st.category IN ('done', 'completed'), false) AS ticket_completed,
       a.state AS attempt_state,
       (m.id IS NOT NULL) AS has_manifest,
       COALESCE(
           m.id IS NOT NULL
           AND t.current_manifest_id = m.id
           AND m.acceptance_revision = COALESCE((t.details->>'acceptance_revision')::bigint, 1),
           false
       ) AS current_target,
       rq.state AS latest_request_state,
       rv.verdict AS latest_verdict,
       COALESCE(NULLIF(rv.details->>'reason', ''), NULLIF(rq.details->>'reason', '')) AS verdict_reason,
       COALESCE(
           m.id IS NOT NULL AND EXISTS (
               SELECT 1 FROM checklist.findings f
               WHERE f.project_id = bm.project_id AND f.task_id = bm.task_id
                 AND f.state = 'open' AND f.severity <> 'advice'
           ),
           false
       ) AS has_blocking_finding
FROM checklist.batch_members bm
LEFT JOIN checklist.tickets t
  ON (t.project_id, t.id) = (bm.project_id, bm.task_id)
  AND NOT t.trashed AND NOT t.purged
LEFT JOIN checklist.statuses st
  ON (st.project_id, st.id) = (t.project_id, t.status_id)
LEFT JOIN LATERAL (
    SELECT a.id, a.state
    FROM checklist.attempts a
    WHERE a.project_id = bm.project_id AND a.details ? 'batch_id'
      AND a.details->>'batch_id' = bm.batch_id
      AND a.details->>'batch_digest' = $3
      AND a.phase = $4 AND a.task_id = bm.task_id
    ORDER BY a.started_at DESC NULLS LAST, a.id DESC
    LIMIT 1
) a ON true
LEFT JOIN LATERAL (
    SELECT m.id, m.acceptance_revision
    FROM checklist.manifests m
    WHERE m.project_id = bm.project_id AND m.task_id = bm.task_id
      AND a.id IS NOT NULL AND a.state <> 'active'
      AND (($4 = 'review' AND m.id = bm.snapshot->>'target_manifest_id')
           OR ($4 <> 'review' AND m.attempt_id = a.id))
    ORDER BY m.created_at DESC, m.id DESC
    LIMIT 1
) m ON true
LEFT JOIN LATERAL (
    SELECT r.id, r.state, r.details
    FROM checklist.review_requests r
    WHERE m.id IS NOT NULL AND r.project_id = bm.project_id
      AND r.task_id = bm.task_id AND r.manifest_id = m.id
      AND ($4 <> 'review' OR r.gate = bm.snapshot->>'gate')
    ORDER BY r.created_at DESC, r.id DESC
    LIMIT 1
) rq ON true
LEFT JOIN LATERAL (
    SELECT v.verdict, v.details
    FROM checklist.reviews v
    WHERE rq.id IS NOT NULL AND v.project_id = bm.project_id
      AND v.review_request_id = rq.id
    ORDER BY v.created_at DESC, v.id DESC
    LIMIT 1
) rv ON true
WHERE bm.project_id = $1 AND bm.batch_id = $2
ORDER BY bm.ordinal ASC, bm.task_id ASC
LIMIT $5 OFFSET $6
