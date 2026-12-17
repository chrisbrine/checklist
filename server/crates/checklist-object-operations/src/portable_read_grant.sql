INSERT INTO checklist.transfer_grants(id,object_id,method,source_scope,generation,locator,expected_bytes,
         hold_id,created_at,expires_at,issuer_id,issuer_generation,portable_export_id,
         portable_manifest_digest,portable_object_sha256,portable_object_version)
VALUES($1,$2,'GET',$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)
