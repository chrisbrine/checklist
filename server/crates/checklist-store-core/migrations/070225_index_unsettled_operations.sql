-- CL-691 batch B2: index the operations and worker jobs that are not settled, so worker
-- turns stop reading every operation. On 16 Dec 2026 production held 37,287 operations,
-- 99.9 % of them terminal, and read all of them about 15 times a second: each operation turn
-- repairs semantic commits and reclaims request-driven operations (checklist-store-admission)
-- and matched worker jobs to operations by text. Each index holds only the few unsettled rows.
-- Plain CREATE INDEX inside the migration transaction: a SHARE lock, so writers of the two
-- tables wait while reads go on; on a production-shaped copy the three builds took < 100 ms.
SET LOCAL search_path TO checklist, pg_catalog;

-- Active operations by method, in admission order per incarnation (exhausted workers,
-- request reclaim, active backup and upload checks, restart reconciliation).
CREATE INDEX operations_active_idx ON operations (method, incarnation, created_at, id)
    WHERE state IN ('queued', 'running');

-- The operations a semantic-commit repair may still settle, and the recoverable ones that a
-- restore clears. A recoverable operation has failed (operations_check2), so this predicate
-- equals the repair's: active, failed and recoverable, or a failed backup_create.
CREATE INDEX operations_unsettled_idx ON operations (id)
    WHERE state IN ('queued', 'running') OR recoverable
       OR (state = 'failed' AND method = 'backup_create');

-- Worker jobs that are not complete, by target. Complete jobs are kept, so the table grows;
-- the repair and restart reconciliation read only the open ones.
CREATE INDEX worker_jobs_open_idx ON worker_jobs (kind, target_id) WHERE state <> 'complete';
