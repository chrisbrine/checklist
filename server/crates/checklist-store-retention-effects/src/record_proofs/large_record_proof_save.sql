-- Store what one exact read of an oversized record's body proved, while the installation is
-- writable and the source is still marked oversized. A transaction that is writing the same
-- source's proof holds advisory lock (713, source); this write then skips instead of waiting.
-- The caller runs it in a savepoint and a refusal only skips the write. An identical proof is
-- left as it is.
INSERT INTO checklist.retention_record_proofs AS p
    (source_project_id,source_id,extraction_version,family,record_id,payload_id,payload_bytes,
     payload_sha256,payload_parts,parts_fingerprint,token_hashes,matched_tokens)
SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12
WHERE EXISTS (SELECT FROM checklist.installation WHERE singleton AND admission_mode='writable')
  AND EXISTS (SELECT FROM checklist.epic_unproven_sources u
              WHERE u.source_project_id=$1 AND u.source_kind='record' AND u.source_id=$2
                AND u.reason='payload_too_large')
  AND pg_try_advisory_xact_lock(713,hashtext($1||'/'||$2))
ON CONFLICT (source_project_id,source_id) DO UPDATE SET
    extraction_version=EXCLUDED.extraction_version,family=EXCLUDED.family,
    record_id=EXCLUDED.record_id,payload_id=EXCLUDED.payload_id,
    payload_bytes=EXCLUDED.payload_bytes,payload_sha256=EXCLUDED.payload_sha256,
    payload_parts=EXCLUDED.payload_parts,parts_fingerprint=EXCLUDED.parts_fingerprint,
    token_hashes=EXCLUDED.token_hashes,matched_tokens=EXCLUDED.matched_tokens,
    verified_at=statement_timestamp()
WHERE (p.extraction_version,p.family,p.record_id,p.payload_id,p.payload_bytes,p.payload_sha256,
       p.payload_parts,p.parts_fingerprint)
      IS DISTINCT FROM
      (EXCLUDED.extraction_version,EXCLUDED.family,EXCLUDED.record_id,EXCLUDED.payload_id,
       EXCLUDED.payload_bytes,EXCLUDED.payload_sha256,EXCLUDED.payload_parts,
       EXCLUDED.parts_fingerprint)
