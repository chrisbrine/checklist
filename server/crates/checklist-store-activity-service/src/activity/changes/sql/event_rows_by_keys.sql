SELECT e.seq, e.id, e.project_id, e.entity_id, e.entity_kind, e.actor, e.kind,
       e.occurred_at_text, e.occurred_epoch, e.payload
FROM unnest($1::timestamptz[], $2::bigint[]) AS k(occurred_at, seq)
CROSS JOIN LATERAL (
    SELECT e.seq, e.id::text AS id, e.project_id::text AS project_id,
           COALESCE(e.entity_id::text,'') AS entity_id,
           COALESCE(e.entity_kind,'') AS entity_kind,
           e.actor::text AS actor, e.kind,
           to_char(e.occurred_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS occurred_at_text,
           floor(EXTRACT(EPOCH FROM e.occurred_at))::bigint AS occurred_epoch,
           e.payload
    FROM checklist.events e
    WHERE e.occurred_at = k.occurred_at
      AND e.seq = k.seq
      AND e.occurred_at >= $3::timestamptz
      AND e.occurred_at <= $4::timestamptz
    LIMIT 1
) e
ORDER BY e.seq ASC
