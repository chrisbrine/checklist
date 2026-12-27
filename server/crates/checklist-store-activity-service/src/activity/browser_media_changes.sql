SELECT e.seq, e.project_id::text AS project_id, classes.projections,
       NULL::text[] AS ticket_ids, NULL::bigint AS entity_revision
FROM checklist.events e CROSS JOIN LATERAL (
  SELECT array_agg(name ORDER BY ordinal) AS projections FROM (VALUES
    (7, 'needs_you', e.project_id = ANY($5::text[]) AND e.entity_kind = 'media_review_type'),
    (11, 'media', e.project_id = ANY($6::text[]) AND e.entity_kind IN (
      'media_round','media_item','media_review_type','media_review_context','media_intake'))
  ) AS candidate(ordinal, name, allowed) WHERE allowed
) classes
WHERE e.occurred_at >= $7::timestamptz AND e.occurred_at <= $8::timestamptz
  AND e.seq > $1 AND e.seq <= $2 AND e.project_id = ANY($4::text[]) AND classes.projections IS NOT NULL
  AND e.visibility IN ('project','owner')
ORDER BY e.seq LIMIT $3
