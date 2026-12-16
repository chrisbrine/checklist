INSERT INTO checklist.objects(id,object_series_id,kind,revision,object_version,bucket,bucket_role,
           object_key,display_name,size,sha256,state,created_at,updated_at)
VALUES($1,$1,'backup',1,1,$2,'operator_recovery',$3,'backup',$4,$5,'verifying',clock_timestamp(),clock_timestamp())
