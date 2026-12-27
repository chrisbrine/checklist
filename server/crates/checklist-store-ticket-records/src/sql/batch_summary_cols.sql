b.id::text AS id,
       b.project_id::text AS project_id,
       b.triage_id::text AS triage_id,
       COALESCE(NULLIF(b.details->>'name', ''), NULLIF(b.details->>'label', ''), NULLIF(b.details->>'title', '')) AS name,
       b.phase AS phase,
       COALESCE(mem.total, 0)::bigint AS member_count,
       to_char(COALESCE(b.created_at, to_timestamp(0)) AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') AS created_at,
       COALESCE(
           NULLIF(b.details->>'submitted_at', ''),
           CASE WHEN att.latest_submitted IS NOT NULL
                THEN to_char(att.latest_submitted AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') END,
           CASE WHEN claim.created_at IS NOT NULL
                THEN to_char(claim.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') END
       ) AS submitted_at,
       COALESCE(
           NULLIF(b.details->>'finished_at', ''),
           CASE WHEN disp.created_at IS NOT NULL
                THEN to_char(disp.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') END,
           CASE WHEN mem.total > 0 AND att.active_count = 0 AND mem.completed_count >= mem.total AND att.latest_ended IS NOT NULL
                THEN to_char(att.latest_ended AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') END
       ) AS finished_at,
       (claim.id IS NOT NULL) AS has_claim,
       COALESCE(att.total_count > 0, false) AS has_attempts,
       COALESCE(att.active_count, 0)::bigint AS active_attempts,
       COALESCE(mem.completed_count, 0)::bigint AS completed_members,
       disp.state AS disposition_state,
       CASE WHEN disp.created_at IS NOT NULL
            THEN to_char(disp.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS"Z"') END AS disposition_at