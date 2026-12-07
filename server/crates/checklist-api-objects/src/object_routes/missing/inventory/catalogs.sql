INSERT INTO checklist.move_import (target_incarnation,source_incarnation,source_snapshot,source_fence,
    source_fence_digest,source_capture_manifest,manifest_digest,target_build,bucket,object_namespace,
    namespace_token,namespace_verified,staging_budget)
SELECT '00000000-0000-0000-0000-000000000001',gen_random_uuid(),d,gen_random_uuid(),d,d,d,d,
    'synthetic-managed',d,gen_random_uuid(),true,1048576 FROM (SELECT decode(repeat('12',32),'hex') AS d) hash;

INSERT INTO checklist.internal_receipts (id,family,revision,state,details)
SELECT 'backup-historical-catalog:' || lpad(n::text,2,'0'),'legacy_backup_catalog',1,'historical',
    jsonb_build_object('path','objects/backup-catalogs/catalog-' || n,'sha256',repeat('ab',32),'size',1)
FROM generate_series(2,50) n;
INSERT INTO checklist.internal_receipts (id,family,revision,state,details) VALUES
    ('backup-historical-catalog:00-settled','legacy_backup_catalog',1,'historical',
     jsonb_build_object('path','objects/backup-catalogs/settled','sha256',repeat('ab',32),'size',1)),
    ('backup-historical-catalog:01-malformed','legacy_backup_catalog',1,'historical','{"size":999999999999999999999}'),
    ('backup-historical-catalog:99-unrelated','unrelated',1,'historical','{}');

INSERT INTO checklist.workflow_records (id,family,revision,state,details)
VALUES ('storage-managed-loss:4d0bf481e8694da41bf7371e99240f1e27e6b251f4e5614a22eacc2feaba4f77',
    'legacy_managed_loss',1,'historical',
    jsonb_build_object('format',1,'authority','metadata:backup-historical-catalog:00-settled:historical_catalog',
        'family','historical_backup_catalog','record_id','backup-historical-catalog:00-settled',
        'relative_path','objects/backup-catalogs/settled','kind','file','executable',false,
        'expected_sha256',repeat('ab',32),'expected_size',1,'last_known_sha256',repeat('ab',32),
        'last_known_size',1,'found_at','2026-12-04T00:00:00Z'));
