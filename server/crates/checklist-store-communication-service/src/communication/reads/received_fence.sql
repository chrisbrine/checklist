-- O(1) received fence from `event_fence_counters` (CL-691 B3). No writer or import has ever
-- produced `message_delivery_updated`, so that former branch stays absent. $1 projects.
SELECT COALESCE(max(max_seq),0)
FROM checklist.event_fence_counters
WHERE project_id=ANY($1::text[]) AND project_id<>''
  AND family=ANY('{message,delivery,session,task,status,attempt}'::text[])
