-- Add the body tokens one exact read found to the proof of that same body, while the
-- installation is writable and no other transaction writes that proof (advisory lock 713).
-- The caller runs it in a savepoint and a refusal only skips it.
UPDATE checklist.retention_record_proofs p
SET matched_tokens=ARRAY(SELECT DISTINCT t FROM unnest(p.matched_tokens||$5::text[]) AS t ORDER BY t)
WHERE p.source_project_id=$1 AND p.source_id=$2 AND p.extraction_version=$3
  AND p.payload_id=$4 AND p.parts_fingerprint=$6
  AND EXISTS (SELECT FROM checklist.installation WHERE singleton AND admission_mode='writable')
  AND pg_try_advisory_xact_lock(713,hashtext(p.source_project_id||'/'||p.source_id))
