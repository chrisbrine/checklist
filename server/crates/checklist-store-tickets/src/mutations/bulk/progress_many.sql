SELECT task_id::text, kind, count(*)::bigint AS total,
       COALESCE(max(rev), 0::bigint) AS max_rev,
       COALESCE(sum(rev), 0::numeric)::bigint AS sum_rev,
       COALESCE(max(row_id), ''::text) AS max_id
FROM (
  SELECT task_id, 'attempt'::text AS kind, revision::bigint AS rev, id::text AS row_id
  FROM checklist.attempts WHERE project_id = $1 AND task_id = ANY($2::text[])
  UNION ALL
  SELECT task_id, 'review_request'::text, revision::bigint, id::text
  FROM checklist.review_requests WHERE project_id = $1 AND task_id = ANY($2::text[])
  UNION ALL
  SELECT task_id, 'review'::text, revision::bigint, id::text
  FROM checklist.reviews WHERE project_id = $1 AND task_id = ANY($2::text[])
  UNION ALL
  SELECT task_id, 'request'::text, revision::bigint, id::text
  FROM checklist.human_requests WHERE project_id = $1 AND task_id = ANY($2::text[])
) observed
GROUP BY task_id, kind
