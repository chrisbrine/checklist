-- CL-782: closed tickets with due managed objects and a cleanup backup of each, so the
-- object cleanup consumers reach their retained_reference branch. Records name o1 by key
-- (same project), o3 by ID (other project) and o4 by key (the only object of t-held);
-- o2 is named by nothing and is clearable. Needs the oracle SEED (projects, e-1).
INSERT INTO checklist.statuses (project_id, id, revision, name, category, sort_order)
VALUES ('proj-a', 'st-done', 1, 'Done', 'done', 2);
INSERT INTO checklist.tickets (project_id, id, key, revision, epic_id, status_id, title, brief, kind,
    readiness, priority, sort_order, created_at, updated_at, closed_at, details)
VALUES ('proj-a', 't-closed', 'PA-8', 1, 'e-1', 'st-done', 'closed', 'brief', 'work', 'ready', 'high', 8,
        '2026-11-01T00:00:00Z', '2026-11-01T00:00:00Z', '2026-11-02T00:00:00Z', '{}'),
       ('proj-a', 't-held', 'PA-9', 1, 'e-1', 'st-done', 'held', 'brief', 'work', 'ready', 'high', 9,
        '2026-11-01T00:00:00Z', '2026-11-01T00:00:00Z', '2026-11-02T00:00:00Z', '{}');
INSERT INTO checklist.objects (id, object_series_id, project_id, ticket_id, kind, revision, object_version,
    bucket, bucket_role, object_key, display_name, size, sha256, state, retain_until, created_at, updated_at)
SELECT ('c1782000-0000-4000-8000-00000000000' || n)::uuid, ('c1782000-0000-4000-8000-00000000010' || n)::uuid,
       'proj-a', CASE WHEN n = 4 THEN 't-held' ELSE 't-closed' END, 'attachment', 1, 1, 'managed', 'managed',
       'proj-a/obj-' || n, 'obj-' || n, 1, sha256(convert_to('obj-' || n, 'UTF8')), 'available',
       '2026-11-03T00:00:00Z', '2026-11-01T00:00:00Z', '2026-11-01T00:00:00Z'
FROM generate_series(1, 4) n;
INSERT INTO checklist.objects (id, object_series_id, project_id, ticket_id, kind, revision, object_version,
    bucket, bucket_role, object_key, display_name, size, sha256, state, created_at, updated_at)
VALUES ('c1782000-0000-4000-8000-000000000999', 'c1782000-0000-4000-8000-000000000998', NULL, NULL,
        'backup_manifest', 1, 1, 'recovery', 'operator_recovery', 'system/backups/bk-1/manifest',
        'manifest', 1, sha256('manifest'), 'available', '2026-11-04T00:00:00Z', '2026-11-04T00:00:00Z');
INSERT INTO checklist.backup_generations (id, revision, state, created_at, completed_at, manifest_object,
    manifest_sha256, cleanup_proof_order, verified_at)
VALUES ('bk-1', 1, 'complete', '2026-11-04T00:00:00Z', '2026-11-04T00:00:00Z',
        'c1782000-0000-4000-8000-000000000999', sha256('manifest'), 1, '2026-11-04T00:00:00Z');
INSERT INTO checklist.backup_objects (backup_id, object_id, sha256, size, locator, verified_at)
SELECT 'bk-1', o.id, o.sha256, o.size, 'bk-1/' || o.display_name, '2026-11-04T00:00:00Z'
FROM checklist.objects o WHERE o.bucket_role = 'managed' AND o.project_id = 'proj-a' AND o.display_name LIKE 'obj-%';
INSERT INTO checklist.workflow_records (id, project_id, family, revision, state, details) VALUES
 ('keep-obj-1', 'proj-a', 'note', 1, 'open', '{"keeps":"proj-a/obj-1"}'),
 ('keep-obj-3', 'proj-b', 'note', 1, 'open', '{"keeps":"c1782000-0000-4000-8000-000000000003"}'),
 ('keep-obj-4', 'proj-a', 'note', 1, 'open', '{"keeps":"proj-a/obj-4","e-1":"PA-9"}');
