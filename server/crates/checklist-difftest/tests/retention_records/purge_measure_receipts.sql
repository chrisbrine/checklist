-- CL-682 measurement: terminal receipts $3..$4 whose results name other
-- tickets, each about 1.5 KB with some forty strings.
INSERT INTO checklist.commands(principal,command_id,project_id,method,legacy_digest,state,
    result,semantic_committed)
SELECT $1,'bulk-'||n,$2,'task_get','hash','succeeded',
       jsonb_build_object('task',jsonb_build_object('id','other-'||(n%5000),'title','Synthetic '||n,
           'tags',(SELECT jsonb_agg(md5((n*40+k)::text)) FROM generate_series(1,36) k)),
           'revision',n),
       true
FROM generate_series($3,$4) n
