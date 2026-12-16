SELECT id,bucket,CASE WHEN state='trashed' THEN trash_key ELSE object_key END,
       size::bigint,sha256::bytea
FROM checklist.objects
WHERE bucket_role='managed' AND state IN ('available','trashed')
ORDER BY id LIMIT $1
