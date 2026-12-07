-- Run on a disposable PostgreSQL 19 with the Nalgrove runbook grants applied.
\set ON_ERROR_STOP on

INSERT INTO checklist.installation (server_id, incarnation, admission_mode, event_head)
VALUES ('00000000-0000-0000-0000-000000000001', '00000000-0000-0000-0000-000000000002', 'writable', 5);

CREATE FUNCTION pg_temp.retire(
    target date DEFAULT '2020-01-01',
    server_id uuid DEFAULT '00000000-0000-0000-0000-000000000001',
    incarnation uuid DEFAULT '00000000-0000-0000-0000-000000000002',
    backup_id uuid DEFAULT '00000000-0000-0000-0000-000000000003',
    covered_head bigint DEFAULT 5
)
RETURNS void LANGUAGE sql AS $$
    SELECT checklist.maintain_event_partition(target, false, server_id, incarnation, backup_id, covered_head)
$$;

CREATE FUNCTION pg_temp.approve(target date, head bigint DEFAULT 5)
RETURNS void LANGUAGE sql AS $$
    INSERT INTO checklist.event_partition_retirement_approvals
        (month_start, server_id, incarnation, backup_id, covered_head)
    SELECT target, server_id, incarnation, '00000000-0000-0000-0000-000000000003', head
    FROM checklist.installation
$$;

CREATE FUNCTION pg_temp.check_window(expected_floor bigint, expected_epoch bigint)
RETURNS void LANGUAGE plpgsql AS $$
BEGIN
    IF NOT EXISTS (SELECT FROM checklist.installation
            WHERE event_floor = expected_floor AND event_window_epoch = expected_epoch) THEN
        RAISE EXCEPTION 'unexpected stream fence (expected %, %)', expected_floor, expected_epoch;
    END IF;
    IF (SELECT count(*) FROM checklist.event_ids WHERE seq <= 5) <> 5 THEN
        RAISE EXCEPTION 'event reservation removed';
    END IF;
END
$$;

CREATE FUNCTION pg_temp.refused(test text, expected_state text, reason text, request text DEFAULT 'SELECT pg_temp.retire()')
RETURNS text LANGUAGE plpgsql AS $$
DECLARE
    refusal text;
    state text;
BEGIN
    BEGIN
        EXECUTE request;
    EXCEPTION WHEN OTHERS THEN
        GET STACKED DIAGNOSTICS state = RETURNED_SQLSTATE, refusal = MESSAGE_TEXT;
    END;
    IF state IS DISTINCT FROM expected_state OR strpos(refusal, reason) = 0 THEN
        RAISE EXCEPTION '% failed (expected %, got %: %)', test, expected_state, state, refusal;
    END IF;
    PERFORM pg_temp.check_window(0, 0);
    IF to_regclass('checklist.events_2020_01') IS NULL THEN
        RAISE EXCEPTION 'refusal removed the partition';
    END IF;
    RETURN test || ' passed';
END
$$;

SET ROLE final_fix_a_api;
SELECT checklist.maintain_event_partition('2020-01-01', true);
SELECT checklist.maintain_event_partition('2020-02-01', true);
SELECT checklist.maintain_event_partition('2020-03-01', true);
SELECT checklist.maintain_event_partition('2020-04-01', true);
SELECT checklist.maintain_event_partition(date_trunc('month', clock_timestamp() AT TIME ZONE 'UTC')::date, true);
SELECT checklist.maintain_event_partition('2020-01-01', true);
RESET ROLE;

INSERT INTO checklist.event_ids VALUES
    ('one', 1, '2020-01-05 00:00+00'), ('two', 2, '2020-02-05 00:00+00'), ('three', 3, '2020-03-05 00:00+00'),
    ('four', 4, '2020-02-06 00:00+00'), ('five', 5, '2020-01-06 00:00+00');
INSERT INTO checklist.events (seq, occurred_at, id, actor, kind, visibility, payload)
SELECT seq, occurred_at, id, 'actor', 'fixture', 'project', '{}' FROM checklist.event_ids;

SELECT pg_temp.refused('invalid day', '22023', 'first day',
    $$SELECT pg_temp.retire(target => '2020-01-02')$$);
SELECT pg_temp.refused('current month', 'CL001', 'month is retained',
    $$SELECT pg_temp.retire(target => date_trunc('month', clock_timestamp() AT TIME ZONE 'UTC')::date)$$);
SELECT pg_temp.refused('future month', 'CL001', 'month is retained',
    $$SELECT pg_temp.retire(target => (date_trunc('month', clock_timestamp() AT TIME ZONE 'UTC') + interval '1 month')::date)$$);
SELECT 1 AS cutoff_boundary
WHERE NOT checklist.event_month_retirement_age('2020-02-01', '2020-02-02 23:59:59.999999+00')
    AND checklist.event_month_retirement_age('2020-02-01', '2020-02-03 00:00:00+00') \gset
SELECT pg_temp.refused('missing backup', 'CL001', 'verified backup');
SELECT pg_temp.refused('negative approval head', 'CL001', 'retirement proof is missing',
    'SELECT pg_temp.retire(covered_head => -1)');

CREATE TABLE checklist.events_2020_05 (seq bigint);
CREATE TABLE checklist.events_2020_06 PARTITION OF checklist.events
    FOR VALUES FROM ('2020-06-01 00:00+00') TO ('2020-06-15 00:00+00');
SELECT pg_temp.refused('unattached lookalike', '55000', 'attachment or bounds',
    $$SELECT pg_temp.retire(target => '2020-05-01')$$);
SELECT pg_temp.refused('wrong bounds', '55000', 'attachment or bounds',
    $$SELECT pg_temp.retire(target => '2020-06-01')$$);

INSERT INTO checklist.backup_generations (id, revision, state, created_at, completed_at, verified_at, applied_event_head)
VALUES ('00000000-0000-0000-0000-000000000003', 1, 'complete', now(), now(), now(), 5);
SELECT pg_temp.refused('backup without a manifest', 'CL001', 'verified backup');
SELECT pg_temp.approve('2020-01-01');

SET ROLE final_fix_a_api;
INSERT INTO checklist.objects
    (id, object_series_id, kind, revision, object_version, bucket, object_key,
     display_name, size, sha256, state, created_at, updated_at)
VALUES ('00000000-0000-0000-0000-000000000006', '00000000-0000-0000-0000-000000000006',
    'backup_manifest', 1, 1, 'managed', 'fixture/manifest', 'Synthetic object',
    64, decode(repeat('00',32),'hex'), 'available', now(), now());
SELECT pg_temp.refused('API recovery object insert', '42501', 'backup write authority',
    $$INSERT INTO checklist.objects
          (id, object_series_id, kind, revision, object_version, bucket, bucket_role, object_key,
           display_name, size, sha256, state, created_at, updated_at)
      SELECT gen_random_uuid(), gen_random_uuid(), kind, revision, object_version,
             'checklist-recovery', 'operator_recovery', 'system/backups/fixture/manifest',
             display_name, size, sha256, state, created_at, updated_at
      FROM checklist.objects WHERE object_key = 'fixture/manifest'$$);
SELECT pg_temp.refused('API ordinary object cannot become a recovery object', '42501', 'backup write authority',
    $$UPDATE checklist.objects SET bucket_role = 'operator_recovery', object_key = 'system/backups/fixture/manifest'
      WHERE object_key = 'fixture/manifest'$$);
SELECT pg_temp.refused('API backup manifest binding', '42501', 'permission denied',
    $$UPDATE checklist.backup_generations SET manifest_object = '00000000-0000-0000-0000-000000000006'$$);
SELECT pg_temp.refused('API-written object cannot satisfy approved retirement', 'CL001', 'verified backup');
UPDATE checklist.objects SET display_name = 'Updated synthetic object' WHERE object_key = 'fixture/manifest'
RETURNING id AS api_updated_managed_object \gset
DELETE FROM checklist.objects WHERE object_key = 'fixture/manifest' RETURNING id AS api_deleted_managed_object \gset
RESET ROLE;

SET ROLE final_fix_a_recovery;
INSERT INTO checklist.objects
    (id, object_series_id, kind, revision, object_version, bucket, bucket_role, object_key,
     display_name, size, sha256, state, created_at, updated_at)
VALUES ('00000000-0000-0000-0000-000000000005', '00000000-0000-0000-0000-000000000005',
    'backup_manifest', 1, 1, 'checklist-recovery', 'operator_recovery',
    'system/backups/00000000-0000-0000-0000-000000000003/manifest/00000000-0000-0000-0000-000000000005',
    'Synthetic manifest', 64, decode(repeat('00',32),'hex'), 'missing', now(), now());
UPDATE checklist.backup_generations SET manifest_object = '00000000-0000-0000-0000-000000000005',
    manifest_sha256 = decode(repeat('00',32),'hex');
RESET ROLE;

SET ROLE final_fix_a_api;
SELECT pg_temp.refused('API recovery object update', '42501', 'backup write authority',
    $$UPDATE checklist.objects SET state = 'available' WHERE bucket_role = 'operator_recovery'$$);
SELECT pg_temp.refused('API recovery object cannot become an ordinary object', '42501', 'backup write authority',
    $$UPDATE checklist.objects SET bucket_role = 'managed', object_key = 'fixture/retained-manifest'
      WHERE bucket_role = 'operator_recovery'$$);
SELECT pg_temp.refused('API recovery object delete', '42501', 'backup write authority',
    $$DELETE FROM checklist.objects WHERE bucket_role = 'operator_recovery'$$);
SELECT pg_temp.refused('API approval update', '42501', 'permission denied',
    $$UPDATE checklist.event_partition_retirement_approvals SET covered_head = covered_head$$);
SELECT pg_temp.refused('API retirement with an approved but unavailable manifest', 'CL001', 'verified backup');
RESET ROLE;
SELECT 1 AS refused_retirement_kept_approval
WHERE EXISTS (SELECT FROM checklist.event_partition_retirement_approvals a
    JOIN checklist.installation i USING (server_id, incarnation)
    WHERE a.month_start = '2020-01-01' AND a.covered_head = 5
      AND a.backup_id = '00000000-0000-0000-0000-000000000003') \gset
DELETE FROM checklist.event_partition_retirement_approvals WHERE month_start = '2020-01-01';

SET ROLE final_fix_a_recovery;
UPDATE checklist.objects SET state = 'available', sha256 = decode(repeat('ff',32),'hex');
RESET ROLE;
SELECT pg_temp.refused('different manifest digest', 'CL001', 'verified backup');
UPDATE checklist.objects SET sha256 = decode(repeat('00',32),'hex'), provider_version = 'versioned';
SELECT pg_temp.refused('versioned recovery manifest', 'CL001', 'verified backup');
UPDATE checklist.objects SET provider_version = NULL, bucket = 'other-recovery';
SELECT pg_temp.refused('manifest in the wrong bucket', 'CL001', 'verified backup');
UPDATE checklist.objects SET bucket = 'checklist-recovery',
    object_key = 'system/backups/00000000-0000-0000-0000-000000000003/manifest/wrong-object';
SELECT pg_temp.refused('manifest with the wrong object key', 'CL001', 'verified backup');
UPDATE checklist.objects
SET object_key = 'system/backups/00000000-0000-0000-0000-000000000003/manifest/00000000-0000-0000-0000-000000000005';
UPDATE checklist.backup_generations SET state = 'incomplete';
SELECT pg_temp.refused('incomplete backup', 'CL001', 'verified backup');
UPDATE checklist.backup_generations SET state = 'complete', verified_at = NULL;
SELECT pg_temp.refused('unverified backup', 'CL001', 'verified backup');
UPDATE checklist.backup_generations SET verified_at = now(), completed_at = NULL;
SELECT pg_temp.refused('no completed backup', 'CL001', 'verified backup');
UPDATE checklist.backup_generations SET completed_at = now(), applied_event_head = NULL;
SELECT pg_temp.refused('backup without a frontier', 'CL001', 'verified backup');
UPDATE checklist.backup_generations SET applied_event_head = 5;

SELECT pg_temp.refused('missing approval', 'CL001', 'approval does not match');
SELECT pg_temp.approve('2020-01-01', 4);
SELECT pg_temp.refused('short approved frontier', 'CL001', 'does not cover', 'SELECT pg_temp.retire(covered_head => 4)');
SELECT pg_temp.refused('different approved frontier', 'CL001', 'approval does not match');
UPDATE checklist.event_partition_retirement_approvals SET covered_head = 5;
SELECT pg_temp.refused('foreign server', 'CL001', 'approval does not match',
    $$SELECT pg_temp.retire(server_id => '00000000-0000-0000-0000-000000000004')$$);
SELECT pg_temp.refused('foreign incarnation', 'CL001', 'approval does not match',
    $$SELECT pg_temp.retire(incarnation => '00000000-0000-0000-0000-000000000004')$$);
UPDATE checklist.backup_generations SET applied_event_head = 4;
SELECT pg_temp.refused('short backup frontier', 'CL001', 'does not cover');
UPDATE checklist.backup_generations SET applied_event_head = 5;
UPDATE checklist.installation SET event_head = 4;
SELECT pg_temp.refused('short installation frontier', 'CL001', 'does not cover');
UPDATE checklist.installation SET event_head = 5, admission_mode = 'fenced';
SELECT pg_temp.refused('fenced installation', 'CL001', 'matching writable installation');
UPDATE checklist.installation SET admission_mode = 'writable';

INSERT INTO checklist.promotion_boundary (source_snapshot_id, source_fence_id, target_incarnation)
SELECT decode(repeat('00',32),'hex'), server_id, incarnation FROM checklist.installation;
SELECT pg_temp.refused('unpromoted installation', '55000', 'retirement is fenced');
DELETE FROM checklist.promotion_boundary;

BEGIN;
INSERT INTO checklist.event_ids VALUES ('misplaced', 6, '1970-01-01 00:00+00');
INSERT INTO checklist.events (seq, occurred_at, id, actor, kind, visibility, payload)
SELECT seq, occurred_at, id, 'actor', 'fixture', 'project', '{}' FROM checklist.event_ids WHERE seq = 6;
SELECT pg_temp.refused('nonempty default partition', '55000', 'retirement is fenced');
ROLLBACK;

BEGIN ISOLATION LEVEL REPEATABLE READ;
SELECT pg_temp.refused('old snapshot', '55000', 'read-committed transaction');
ROLLBACK;
BEGIN READ ONLY;
SELECT pg_temp.refused('read-only transaction', '55000', 'read-committed transaction');
ROLLBACK;

SET ROLE final_fix_a_api;
DO $$
BEGIN
    IF NOT has_function_privilege('checklist.maintain_event_partition(date,boolean,uuid,uuid,uuid,bigint)', 'EXECUTE')
        OR has_function_privilege('checklist.guard_recovery_object_writes()', 'EXECUTE')
        OR has_table_privilege('checklist.event_partition_retirement_approvals', 'INSERT,UPDATE,DELETE,TRUNCATE')
        OR has_table_privilege('checklist.backup_generations', 'INSERT,UPDATE,DELETE,TRUNCATE')
        OR has_table_privilege('checklist.objects', 'TRUNCATE')
        OR EXISTS (SELECT FROM unnest(ARRAY['id', 'state', 'verified_at', 'completed_at',
            'applied_event_head', 'manifest_object', 'manifest_sha256']) AS proof(col)
            WHERE has_column_privilege('checklist.backup_generations', col, 'INSERT,UPDATE'))
        OR NOT has_column_privilege('checklist.backup_generations', 'pinned', 'UPDATE') THEN
        RAISE EXCEPTION 'partition maintenance API grants differ';
    END IF;
    BEGIN
        PERFORM checklist.maintain_event_partition('2020-01-01', false);
        RAISE EXCEPTION 'API retirement did not require proof';
    EXCEPTION WHEN SQLSTATE 'CL001' THEN
        NULL;
    END;
    BEGIN
        PERFORM checklist.maintain_event_partition(
            '2020-03-01', false, '00000000-0000-0000-0000-000000000001',
            '00000000-0000-0000-0000-000000000002', '00000000-0000-0000-0000-000000000003', 5);
        RAISE EXCEPTION 'API retirement accepted proof from a different month';
    EXCEPTION WHEN SQLSTATE 'CL001' THEN
        NULL;
    END;
END
$$;
RESET ROLE;
SELECT pg_temp.check_window(0, 0);
SELECT 'direct role and proof grants passed';

LISTEN checklist_changes;
BEGIN;
SELECT pg_temp.retire();
SELECT pg_temp.check_window(1, 1);
ROLLBACK;
SELECT pg_temp.check_window(0, 0);
SELECT 1 AS rollback_restored WHERE to_regclass('checklist.events_2020_01') IS NOT NULL \gset

SET ROLE final_fix_a_api;
SELECT checklist.maintain_event_partition(
    '2020-01-01', false, '00000000-0000-0000-0000-000000000001',
    '00000000-0000-0000-0000-000000000002', '00000000-0000-0000-0000-000000000003', 5);
RESET ROLE;
SELECT pg_temp.check_window(1, 1);
SELECT 1 AS nonprefix_drop
WHERE to_regclass('checklist.events_2020_01') IS NULL
    AND NOT EXISTS (SELECT FROM checklist.event_partition_retirement_approvals) \gset
SELECT pg_temp.retire();
SELECT pg_temp.check_window(1, 1);
SELECT pg_temp.approve('2020-03-01');
SELECT pg_temp.retire(target => '2020-03-01');
SELECT pg_temp.check_window(1, 2);
SELECT pg_temp.approve('2020-02-01');
SELECT pg_temp.retire(target => '2020-02-01');
SELECT pg_temp.check_window(4, 2);
SELECT pg_temp.approve('2020-04-01');
SELECT pg_temp.retire(target => '2020-04-01');
SELECT pg_temp.check_window(4, 2);
SELECT 1 AS empty_drop
WHERE to_regclass('checklist.events_2020_04') IS NULL
    AND NOT EXISTS (SELECT FROM checklist.event_partition_retirement_approvals) \gset
SELECT checklist.maintain_event_partition('2020-01-01', true);
DO $$
BEGIN
    BEGIN
        PERFORM pg_temp.retire();
        RAISE EXCEPTION 'consumed approval was accepted after partition recreation';
    EXCEPTION WHEN SQLSTATE 'CL001' THEN
        NULL;
    END;
END
$$;
SELECT 'rollback, non-prefix, prefix, retry, empty month and consumed approval passed';
