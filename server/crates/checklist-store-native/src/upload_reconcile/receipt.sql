-- The same cleanup receipt a request drive records, so a later replay of the original
-- command reads this outcome; `reconciled` records the cause and the interrupted operation.
INSERT INTO checklist.internal_receipts
    (id, project_id, family, revision, subject_id, state, created_at, details)
VALUES ('upload-cleanup:' || $1::text, $2, 'upload_cleanup', 1, $1::text, 'quarantined',
    clock_timestamp(), $3)
