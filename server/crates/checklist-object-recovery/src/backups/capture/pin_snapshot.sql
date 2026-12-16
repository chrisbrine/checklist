INSERT INTO checklist.backup_capture_locators(backup_id,object_id,size,sha256,locator)
SELECT $1,id,size,sha256,jsonb_build_object('bucket',bucket,'key',
       CASE WHEN state='trashed' THEN trash_key ELSE object_key END)
FROM checklist.objects WHERE bucket_role='managed' AND state IN ('available','trashed')
