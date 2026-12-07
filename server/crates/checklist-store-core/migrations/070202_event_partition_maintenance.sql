CREATE TABLE checklist.event_partition_retirement_approvals (
    month_start date NOT NULL,
    server_id uuid NOT NULL,
    incarnation uuid NOT NULL,
    backup_id checklist.entity_id NOT NULL REFERENCES checklist.backup_generations,
    covered_head bigint NOT NULL CHECK (covered_head >= 0),
    PRIMARY KEY (incarnation, month_start)
);

-- The normal object ACL also covers recovery objects. Check both row versions
-- so a normal object cannot become a recovery proof through an update.
CREATE FUNCTION checklist.guard_recovery_object_writes()
RETURNS trigger
LANGUAGE plpgsql
SET search_path = pg_catalog, pg_temp
AS $$
BEGIN
    IF ((TG_OP <> 'INSERT' AND OLD.bucket_role = 'operator_recovery')
        OR (TG_OP <> 'DELETE' AND NEW.bucket_role = 'operator_recovery'))
        AND NOT has_function_privilege('checklist.guard_recovery_object_writes()', 'EXECUTE') THEN
        RAISE EXCEPTION 'recovery objects require backup write authority' USING ERRCODE = '42501';
    END IF;
    RETURN CASE WHEN TG_OP = 'DELETE' THEN OLD ELSE NEW END;
END;
$$;

REVOKE ALL ON FUNCTION checklist.guard_recovery_object_writes() FROM PUBLIC;

CREATE TRIGGER guard_recovery_object_writes
BEFORE INSERT OR UPDATE OR DELETE ON checklist.objects
FOR EACH ROW EXECUTE FUNCTION checklist.guard_recovery_object_writes();

CREATE FUNCTION checklist.event_month_retirement_age(month_end date, checked_at timestamptz)
RETURNS boolean LANGUAGE sql IMMUTABLE STRICT
RETURN (month_end::timestamp AT TIME ZONE 'UTC') <= checked_at - interval '48 hours';

CREATE FUNCTION checklist.maintain_event_partition(
    month_start date,
    create_partition boolean,
    expected_server uuid DEFAULT NULL,
    expected_incarnation uuid DEFAULT NULL,
    verified_backup uuid DEFAULT NULL,
    approved_head bigint DEFAULT NULL
)
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = pg_catalog, pg_temp
SET TimeZone = 'UTC'
SET DateStyle = 'ISO, YMD'
AS $$
DECLARE
    month_end date;
    child_name text;
    child_oid regclass;
    expected_bound text;
    approval checklist.event_partition_retirement_approvals%ROWTYPE;
    backup_head bigint;
    current_head bigint;
    current_floor bigint;
    retired_head bigint;
    surviving_seq bigint;
BEGIN
    IF month_start IS NULL OR create_partition IS NULL
        OR month_start < DATE '0001-01-01' OR month_start > DATE '9998-12-01'
        OR EXTRACT(DAY FROM month_start) <> 1 THEN
        RAISE EXCEPTION 'expected the first day of an event month' USING ERRCODE = '22023';
    END IF;
    month_end := (month_start + INTERVAL '1 month')::date;
    child_name := 'events_' || to_char(month_start, 'YYYY_MM');

    IF NOT create_partition THEN
        IF NOT checklist.event_month_retirement_age(month_end, clock_timestamp())
            OR expected_server IS NULL OR expected_incarnation IS NULL
            OR verified_backup IS NULL OR approved_head IS NULL OR approved_head < 0 THEN
            RAISE EXCEPTION 'event month is retained or retirement proof is missing' USING ERRCODE = 'CL001';
        END IF;
        -- A snapshot established before these locks may miss a just-committed event.
        IF current_setting('transaction_isolation') <> 'read committed'
            OR current_setting('transaction_read_only') = 'on' OR pg_is_in_recovery() THEN
            RAISE EXCEPTION 'event retirement requires a writable read-committed transaction' USING ERRCODE = '55000';
        END IF;
        -- The admission key is ADMISSION_LOCK in checklist-store-core/src/fence.rs.
        PERFORM pg_advisory_xact_lock(0x434C41444D495401::bigint);
        -- Include children so writes addressed directly to a child cannot change the proof set.
        LOCK TABLE checklist.events IN ACCESS EXCLUSIVE MODE;
        LOCK TABLE checklist.promotion_boundary IN SHARE MODE;
    END IF;
    child_oid := to_regclass(format('checklist.%I', child_name));
    IF child_oid IS NULL AND create_partition THEN
        EXECUTE format(
            'CREATE TABLE IF NOT EXISTS checklist.%I PARTITION OF checklist.events FOR VALUES FROM (%L) TO (%L)',
            child_name, month_start::timestamptz, month_end::timestamptz
        );
        child_oid := to_regclass(format('checklist.%I', child_name));
    END IF;

    expected_bound := format(
        'FOR VALUES FROM (%L) TO (%L)', month_start::timestamptz, month_end::timestamptz
    );
    IF child_oid IS NOT NULL AND NOT EXISTS (
        SELECT FROM pg_class c JOIN pg_inherits i ON i.inhrelid = c.oid
        WHERE c.oid = child_oid AND c.relkind = 'r'
            AND i.inhparent = 'checklist.events'::regclass
            AND pg_get_expr(c.relpartbound, c.oid) = expected_bound
    ) THEN
        RAISE EXCEPTION 'event month partition has unexpected attachment or bounds' USING ERRCODE = '55000';
    END IF;

    IF create_partition THEN
        RETURN;
    END IF;

    SELECT b.applied_event_head INTO backup_head FROM checklist.backup_generations b
        JOIN checklist.objects manifest ON manifest.id = b.manifest_object AND manifest.sha256 = b.manifest_sha256
        WHERE b.id = verified_backup::text AND b.state = 'complete'
            AND b.verified_at IS NOT NULL AND b.completed_at IS NOT NULL
            AND manifest.bucket_role = 'operator_recovery' AND manifest.state = 'available'
            AND manifest.provider_version IS NULL AND manifest.bucket = 'checklist-recovery'
            AND manifest.object_key = 'system/backups/' || b.id::text || '/manifest/' || manifest.id::text
        FOR SHARE OF b, manifest;
    IF backup_head IS NULL THEN
        RAISE EXCEPTION 'event retirement requires a verified backup' USING ERRCODE = 'CL001';
    END IF;

    IF child_oid IS NOT NULL THEN
        SELECT a.* INTO approval FROM checklist.event_partition_retirement_approvals a
            WHERE a.incarnation = expected_incarnation AND a.month_start = maintain_event_partition.month_start
            FOR UPDATE;
        IF NOT FOUND OR approval.server_id <> expected_server OR approval.backup_id <> verified_backup::text
            OR approval.covered_head <> approved_head THEN
            RAISE EXCEPTION 'event retirement approval does not match the target and proof' USING ERRCODE = 'CL001';
        END IF;
    END IF;

    -- Freeze the inputs before taking the event clock row last.
    IF EXISTS (SELECT FROM checklist.promotion_boundary WHERE promoted_at IS NULL)
        OR EXISTS (SELECT FROM checklist.events_default) THEN
        RAISE EXCEPTION 'event retirement is fenced' USING ERRCODE = '55000';
    END IF;
    SELECT event_head, event_floor INTO current_head, current_floor FROM checklist.installation
        WHERE singleton AND server_id = expected_server AND incarnation = expected_incarnation
            AND admission_mode = 'writable'
        FOR UPDATE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'event retirement has no matching writable installation' USING ERRCODE = 'CL001';
    END IF;
    IF child_oid IS NULL THEN
        RETURN; -- A retry after a committed drop has no side effects.
    END IF;

    EXECUTE format('SELECT max(seq) FROM checklist.%I', child_name) INTO retired_head;
    IF retired_head > least(approval.covered_head, backup_head, current_head) THEN
        RAISE EXCEPTION 'event retirement proof does not cover every event in the month' USING ERRCODE = 'CL001';
    END IF;
    IF retired_head IS NOT NULL THEN
        SELECT min(seq) INTO surviving_seq FROM checklist.events
            WHERE seq > current_floor AND seq <= retired_head
                AND (occurred_at < month_start::timestamptz OR occurred_at >= month_end::timestamptz);
        UPDATE checklist.installation
            SET event_floor = greatest(current_floor, coalesce(surviving_seq - 1, retired_head)),
                event_window_epoch = event_window_epoch + CASE WHEN surviving_seq IS NULL THEN 0 ELSE 1 END
            WHERE singleton;
        PERFORM pg_notify('checklist_changes', '');
    END IF;
    EXECUTE format('DROP TABLE checklist.%I', child_name);
    DELETE FROM checklist.event_partition_retirement_approvals a
        WHERE a.incarnation = approval.incarnation AND a.month_start = approval.month_start;
END;
$$;

REVOKE ALL ON FUNCTION checklist.maintain_event_partition(date, boolean, uuid, uuid, uuid, bigint) FROM PUBLIC;
REVOKE ALL ON FUNCTION checklist.event_month_retirement_age(date, timestamptz) FROM PUBLIC;
REVOKE ALL ON checklist.event_partition_retirement_approvals FROM PUBLIC;
