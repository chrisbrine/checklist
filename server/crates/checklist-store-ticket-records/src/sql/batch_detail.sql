-- Single batch detail extra columns & joins (CL-921 / CL-864 T8; prefixed by batch_summary_cols.sql).
-- $1 project_id, $2 batch_id, $3 can_read_agents.
       b.revision::bigint AS revision,
       b.policy_revision::bigint AS policy_revision,
       b.triage_revision::bigint AS triage_revision,
       encode(b.digest, 'hex') AS digest_hex,
       COALESCE(NULLIF(b.details->>'reason', ''), NULLIF(disp.details->>'reason', '')) AS reason,
       claim.dispatch_text AS dispatch_text,
       claim.dispatch_actor AS dispatch_actor,
       CASE WHEN claim.created_at IS NOT NULL
            THEN to_char(claim.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') END AS dispatch_at,
       disp.disp_text AS disposition_text,
       disp.disp_actor AS disposition_actor
FROM checklist.batches b
LEFT JOIN LATERAL (
    SELECT count(*)::bigint AS total,
           count(*) FILTER (WHERE st.category IN ('done', 'completed', 'canceled', 'cancelled'))::bigint AS completed_count
    FROM checklist.batch_members bm
    LEFT JOIN checklist.tickets t ON (t.project_id, t.id) = (bm.project_id, bm.task_id)
    LEFT JOIN checklist.statuses st ON (st.project_id, st.id) = (t.project_id, t.status_id)
    WHERE bm.project_id = b.project_id AND bm.batch_id = b.id
) mem ON true
LEFT JOIN LATERAL (
    SELECT w.id, w.created_at,
           COALESCE(NULLIF(w.details->>'reason', ''), 'Batch claimed') AS dispatch_text,
           CASE WHEN $3 THEN NULLIF(COALESCE(
               NULLIF(w.details->>'actor_display', ''),
               CASE WHEN w.actor IN ('owner', 'human') THEN 'Owner'
                    WHEN w.actor = 'system' THEN 'Checklist'
                    ELSE COALESCE((
                        SELECT NULLIF(i.display_label, '')
                        FROM checklist.issuer_bindings i
                        WHERE i.principal = w.actor
                        ORDER BY i.created_at DESC, i.id LIMIT 1
                    ), NULLIF(w.actor, '')) END
           ), '') END AS dispatch_actor
    FROM checklist.workflow_records w
    WHERE w.project_id = b.project_id AND w.family = 'batch_claim' AND w.parent_id = b.id
    ORDER BY w.id
    LIMIT 1
) claim ON true
LEFT JOIN LATERAL (
    SELECT w.state, w.created_at, w.details,
           COALESCE(NULLIF(w.details->>'reason', ''), NULLIF(w.details->>'disposition', ''), COALESCE(w.state, 'discarded')) AS disp_text,
           CASE WHEN $3 THEN NULLIF(COALESCE(
               NULLIF(w.details->>'actor_display', ''),
               CASE WHEN w.actor IN ('owner', 'human') THEN 'Owner'
                    WHEN w.actor = 'system' THEN 'Checklist'
                    ELSE COALESCE((
                        SELECT NULLIF(i.display_label, '')
                        FROM checklist.issuer_bindings i
                        WHERE i.principal = w.actor
                        ORDER BY i.created_at DESC, i.id LIMIT 1
                    ), NULLIF(w.actor, '')) END
           ), '') END AS disp_actor
    FROM checklist.workflow_records w
    WHERE w.project_id = b.project_id AND w.family = 'batch_disposition' AND w.parent_id = b.id
    ORDER BY w.id
    LIMIT 1
) disp ON true
LEFT JOIN LATERAL (
    SELECT count(*)::bigint AS total_count,
           count(*) FILTER (WHERE a.state = 'active')::bigint AS active_count,
           max(CASE WHEN a.state = 'submitted' THEN a.ended_at END) AS latest_submitted,
           max(a.ended_at) AS latest_ended
    FROM checklist.attempts a
    WHERE a.project_id = b.project_id AND a.details ? 'batch_id' AND a.details->>'batch_id' = b.id
) att ON true
WHERE b.project_id = $1 AND b.id = $2
