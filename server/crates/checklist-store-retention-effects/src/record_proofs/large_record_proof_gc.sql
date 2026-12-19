-- Drop proofs whose source is no longer an oversized record source, while the installation
-- is writable, skipping any proof another transaction writes (advisory lock 713). The CASE
-- takes that lock only for an orphaned proof. The caller runs it in a savepoint and a refusal
-- only skips it.
DELETE FROM checklist.retention_record_proofs p
WHERE CASE WHEN EXISTS (SELECT FROM checklist.installation WHERE singleton AND admission_mode='writable')
                AND NOT EXISTS (SELECT FROM checklist.epic_unproven_sources u
                                WHERE u.source_project_id=p.source_project_id AND u.source_kind='record'
                                  AND u.source_id=p.source_id AND u.reason='payload_too_large')
           THEN pg_try_advisory_xact_lock(713,hashtext(p.source_project_id||'/'||p.source_id))
           ELSE false END
