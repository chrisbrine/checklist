-- The next 2,500 commands after ($2,$3) in primary key order. A finished command in the scope of
-- project $1 is returned when its inline answer names one of the keys $4, or when its answer is a
-- payload, which bodies.sql reads. The last command of the page is always returned, and `more`
-- tells whether the page was full. The test is the body of `retention_references`, written inline: a function call
-- for each of many small answers costs more than the test. OFFSET 0 keeps one index probe of
-- `operations` for each answer of another project instead of a hash of the whole table.
WITH page AS MATERIALIZED (
    SELECT principal,command_id,project_id,state,media_redaction_job_id,result,payload_id,
           row_number() OVER (ORDER BY principal,command_id) AS place
    FROM checklist.commands
    WHERE (principal,command_id) > ($2::text COLLATE "C",$3::text COLLATE "C")
    ORDER BY principal,command_id LIMIT 2500
), answers AS MATERIALIZED (
    SELECT p.principal,p.command_id,p.payload_id,EXISTS (
        SELECT FROM jsonb_path_query(p.result,'strict $.**') AS tree(token)
        WHERE CASE jsonb_typeof(token)
            WHEN 'object' THEN token ?| $4::text[]
            WHEN 'string' THEN (token #>> '{}') COLLATE "C" = ANY($4::text[])
            ELSE false END
    ) AS named
    FROM page p
    WHERE p.state IN ('succeeded','failed') AND p.media_redaction_job_id IS NULL
      AND (p.project_id=$1 OR p.project_id IS NULL
        OR EXISTS (SELECT FROM checklist.operations o WHERE o.removal_scope='store'
            AND (o.principal,o.command_id)=(p.principal,p.command_id) OFFSET 0)
        OR EXISTS (SELECT FROM checklist.operations o WHERE o.removal_scope='store'
            AND (o.principal,o.error_command_id)=(p.principal,p.command_id) OFFSET 0))
)
SELECT p.principal::text,p.command_id::text,COALESCE(a.named,false) AS named,
       a.payload_id,b.bytes::bigint AS bytes,(SELECT count(*) FROM page)=2500 AS more
FROM page p
LEFT JOIN answers a ON (a.principal,a.command_id)=(p.principal,p.command_id)
    AND (a.named OR a.payload_id IS NOT NULL)
LEFT JOIN checklist.payloads b ON b.id=a.payload_id
WHERE a.command_id IS NOT NULL OR p.place=(SELECT count(*) FROM page)
ORDER BY p.place
