WITH RECURSIVE
direct(family, tbl, doc) AS (
    SELECT 'attachments','attachments',to_jsonb(t) FROM checklist.attachments t WHERE project_id=$1 AND task_id=$2
    UNION ALL SELECT 'attempts','attempts',to_jsonb(t) FROM checklist.attempts t WHERE project_id=$1 AND task_id=$2
    UNION ALL SELECT 'archive_jobs','storage_jobs',to_jsonb(j) FROM checklist.storage_jobs j
        WHERE project_id=$1 AND task_id=$2 AND kind='archive_cleanup' AND state IN ('completed','canceled')
    UNION ALL SELECT 'cleanup_preview','cleanup_previews',
        to_jsonb(p)||jsonb_build_object('payload_sha256',encode(body.sha256,'hex'))
        FROM checklist.cleanup_previews p LEFT JOIN checklist.payloads body ON body.id=p.payload_id
        WHERE p.project_id=$1 AND p.task_id=$2
    UNION ALL SELECT 'directions','direction_dispositions',to_jsonb(t) FROM checklist.direction_dispositions t WHERE project_id=$1 AND task_id=$2
    UNION ALL SELECT 'findings','findings',to_jsonb(t) FROM checklist.findings t WHERE project_id=$1 AND task_id=$2
    UNION ALL SELECT 'handoffs','handoffs',to_jsonb(t) FROM checklist.handoffs t WHERE project_id=$1 AND task_id=$2
    UNION ALL SELECT 'manifests','manifests',to_jsonb(t) FROM checklist.manifests t WHERE project_id=$1 AND task_id=$2
    UNION ALL SELECT 'messages','messages',to_jsonb(t) FROM checklist.messages t WHERE project_id=$1 AND task_id=$2
    UNION ALL SELECT 'relations','relations',to_jsonb(t) FROM checklist.relations t WHERE project_id=$1 AND source_task_id=$2
    UNION ALL SELECT 'requests','human_requests',to_jsonb(t) FROM checklist.human_requests t WHERE project_id=$1 AND task_id=$2
    UNION ALL SELECT 'reviews','reviews',to_jsonb(t) FROM checklist.reviews t WHERE project_id=$1 AND task_id=$2
    UNION ALL SELECT 'review_requests','review_requests',to_jsonb(t) FROM checklist.review_requests t WHERE project_id=$1 AND task_id=$2
),
linked(family, tbl, doc) AS (
    SELECT 'responses','request_responses',to_jsonb(r) FROM checklist.request_responses r
     JOIN checklist.human_requests h ON (h.project_id,h.id)=(r.project_id,r.request_id)
     WHERE h.project_id=$1 AND h.task_id=$2
    UNION ALL
    SELECT 'deliveries','deliveries',to_jsonb(d) FROM checklist.deliveries d
     JOIN checklist.messages m ON (m.project_id,m.id)=(d.project_id,d.message_id)
     WHERE m.project_id=$1 AND m.task_id=$2
    UNION ALL
    SELECT 'archive_job_pages','storage_job_descriptor_pages',to_jsonb(p)||jsonb_build_object('id',p.page_id)
    FROM checklist.storage_job_descriptor_pages p
    JOIN direct j ON j.family='archive_jobs' AND j.doc->>'id'=p.job_id
    WHERE p.project_id=$1
),
owners(id) AS (
    SELECT $2::text
    UNION SELECT doc->>'id' FROM direct
    UNION SELECT doc->>'id' FROM linked
),
workflow(id) AS (
    SELECT w.id::text FROM checklist.workflow_records w
     WHERE project_id=$1 AND (task_id=$2 OR (task_id IS NULL AND parent_id IN (SELECT id FROM owners)))
    UNION
    SELECT w.id::text FROM checklist.workflow_records w JOIN workflow p ON w.parent_id=p.id
     WHERE w.project_id=$1 AND (w.task_id IS NULL OR w.task_id=$2)
),
selected AS (
    SELECT * FROM direct UNION ALL SELECT * FROM linked
    UNION ALL SELECT 'workflow','workflow_records',to_jsonb(w)
      FROM checklist.workflow_records w JOIN workflow c ON w.id=c.id
    UNION ALL SELECT 'import','import_records',to_jsonb(r)
      FROM checklist.import_records r JOIN workflow p ON r.import_receipt_id=p.id WHERE r.project_id=$1
)
SELECT family, doc->>'id' AS id, CASE WHEN tbl='cleanup_previews' THEN doc->>'preview_id' END AS alias,
    checklist.epic_reference_source_id(tbl,'record',doc)::text AS source_id,
    encode(sha256(convert_to(doc::text,'UTF8')),'hex') AS hash
FROM selected ORDER BY family,id LIMIT $3
