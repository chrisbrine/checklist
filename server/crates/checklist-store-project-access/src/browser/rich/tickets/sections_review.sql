WITH gates AS (
   SELECT r.*,encode(m.digest,'hex') AS sha,latest.verdict,latest.id AS verdict_id
   FROM checklist.review_requests r JOIN checklist.manifests m ON (m.project_id,m.task_id,m.id)=(r.project_id,r.task_id,r.manifest_id)
   LEFT JOIN LATERAL (
     SELECT v.id,v.verdict FROM checklist.reviews v
     WHERE (v.project_id,v.task_id,v.review_request_id)=(r.project_id,r.task_id,r.id)
     ORDER BY v.created_at DESC,v.id DESC LIMIT 1
   ) latest ON true WHERE r.project_id=$1 AND r.task_id=$2
 ), units AS (
   SELECT g.created_at,g.id AS gate_id,0 AS position,g.id,jsonb_build_object('kind','gate',
     'id',g.id,'project_id',g.project_id,'task_id',g.task_id,'revision',g.revision::text,
     'gate',g.gate,'manifest_id',g.manifest_id,'sha256',g.sha,'state',g.state,'verdict',g.verdict,'verdict_id',g.verdict_id) AS row FROM gates g
   UNION ALL
   SELECT g.created_at,g.id,1,f.id,jsonb_build_object('kind','finding','id',f.id,'project_id',f.project_id,
     'task_id',f.task_id,'revision',f.revision::text,'gate',f.gate,'request_id',g.id,
     'manifest_id',g.manifest_id,'sha256',g.sha,'severity',f.severity,'disposition',f.state,
     'parent_gate',jsonb_build_object('id',g.id,'project_id',g.project_id,'task_id',g.task_id,
       'gate',g.gate,'manifest_id',g.manifest_id,'sha256',g.sha),
     'text',COALESCE(f.details->>'text',f.details->>'description',f.details->>'title',''))
   FROM gates g JOIN checklist.reviews v ON (v.project_id,v.task_id,v.review_request_id)=(g.project_id,g.task_id,g.id)
   JOIN checklist.findings f ON (f.project_id,f.task_id,f.first_review_id)=(v.project_id,v.task_id,v.id)
 ) SELECT row FROM units ORDER BY created_at DESC,gate_id,position,id LIMIT $3 OFFSET $4
