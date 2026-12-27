SELECT kind, total, max_rev, sum_rev, max_id FROM (
  SELECT 'attempt'::text AS kind, count(*)::bigint AS total,
         COALESCE(max(revision::bigint), 0::bigint) AS max_rev,
         COALESCE(sum(revision::bigint), 0::numeric)::bigint AS sum_rev,
         COALESCE(max(id::text), ''::text) AS max_id
  FROM checklist.attempts WHERE project_id = $1 AND task_id = $2
  UNION ALL
  SELECT 'review_request'::text, count(*)::bigint,
         COALESCE(max(revision::bigint), 0::bigint),
         COALESCE(sum(revision::bigint), 0::numeric)::bigint,
         COALESCE(max(id::text), ''::text)
  FROM checklist.review_requests WHERE project_id = $1 AND task_id = $2
  UNION ALL
  SELECT 'review'::text, count(*)::bigint,
         COALESCE(max(revision::bigint), 0::bigint),
         COALESCE(sum(revision::bigint), 0::numeric)::bigint,
         COALESCE(max(id::text), ''::text)
  FROM checklist.reviews WHERE project_id = $1 AND task_id = $2
  UNION ALL
  SELECT 'request'::text, count(*)::bigint,
         COALESCE(max(revision::bigint), 0::bigint),
         COALESCE(sum(revision::bigint), 0::numeric)::bigint,
         COALESCE(max(id::text), ''::text)
  FROM checklist.human_requests WHERE project_id = $1 AND task_id = $2
) observed ORDER BY kind
