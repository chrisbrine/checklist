INSERT INTO checklist.objects(id,object_series_id,kind,revision,object_version,bucket,bucket_role,
    object_key,display_name,size,sha256,state,created_at,updated_at)
SELECT id::uuid,id::uuid,kind,1,1,bucket,bucket,object_key,'Fixture',size,decode(repeat('00',32),'hex'),
    state,clock_timestamp(),clock_timestamp()
FROM (VALUES
    ('00000000-0000-4000-8000-000000000001','backup_manifest','operator_recovery','system/backups/older',64,'available'),
    ('00000000-0000-4000-8000-000000000002','backup_manifest','operator_recovery','system/backups/newer',64,'available'),
    ('00000000-0000-4000-8000-000000000003','attachment','managed','fixture-available',17,'available'),
    ('00000000-0000-4000-8000-000000000004','attachment','managed','fixture-missing',34,'missing')
) o(id,kind,bucket,object_key,size,state);

INSERT INTO checklist.backup_generations(id,revision,state,created_at,manifest_object,manifest_sha256,
    verified_at,logical_bytes,upgrade_protection,details)
SELECT id,1,state,stamp::timestamptz,object::uuid,CASE WHEN object IS NOT NULL THEN decode(repeat('00',32),'hex') END,
    CASE WHEN object IS NOT NULL THEN stamp::timestamptz END,bytes,protection,details::jsonb
FROM (VALUES
    ('older-verified','complete','2026-12-01 00:00:00+00','00000000-0000-4000-8000-000000000001',100,'historical','{}'),
    ('newest-verified','complete','2026-12-02 00:00:00+00','00000000-0000-4000-8000-000000000002',200,'historical','{}'),
    ('current','incomplete','2026-12-03 00:00:00+00',NULL,NULL,'current','{}'),
    ('prepared','incomplete','2026-12-04 00:00:00+00',NULL,NULL,'prepared','{}'),
    ('latest-failure','incomplete','2026-12-05 00:00:00+00',NULL,NULL,NULL,'{"failure_code":"NOT_FOUND"}')
) b(id,state,stamp,object,bytes,protection,details);
