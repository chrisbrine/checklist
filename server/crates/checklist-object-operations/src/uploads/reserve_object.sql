INSERT INTO checklist.objects
    (id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,object_key,
     display_name,size,sha256,state,created_at,updated_at)
VALUES($1,$2,$3,$4,$5,1,$6,$7,$8,$9,$10,$11,'reserved',clock_timestamp(),clock_timestamp())
