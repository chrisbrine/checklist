-- CL-1005: Hot SQL plans, targeted indexes, denormalized ticket status_reason,
-- maintained managed object byte counters, and epic_refs_to_values split.
SET LOCAL search_path TO checklist, pg_catalog;

-- 1. Drop redundant index (100% prefix of human_request_overview_idx).
DROP INDEX IF EXISTS checklist.human_requests_outstanding_idx;

-- 2. Targeted hot-path indexes.
CREATE INDEX reviews_project_recent_idx
    ON checklist.reviews (project_id, created_at DESC, id DESC);

ALTER TABLE checklist.event_ids DROP CONSTRAINT event_ids_seq_key;
ALTER TABLE checklist.event_ids ADD CONSTRAINT event_ids_seq_key
    UNIQUE (seq) INCLUDE (occurred_at);

CREATE INDEX operations_restore_preview_idx
    ON checklist.operations (incarnation, terminal_at DESC, id)
    WHERE method = 'restore_preview' AND state = 'succeeded' AND project_id IS NULL;

DROP INDEX checklist.commands_expire_idx;
CREATE INDEX commands_expire_idx
    ON checklist.commands (protected_refcount, state, replay_until, principal, command_id)
    WHERE state IN ('succeeded', 'failed') AND protected_refcount = 0
      AND replay_until IS NOT NULL;

CREATE INDEX operations_incarnation_idx
    ON checklist.operations (incarnation, principal, command_id);

CREATE INDEX events_project_activity_idx
    ON checklist.events (project_id, occurred_at DESC, seq DESC)
    WHERE project_id IS NOT NULL
      AND visibility IN ('project', 'owner', 'session', 'conversation');

CREATE INDEX tickets_trashed_or_purged_idx
    ON checklist.tickets (project_id, id)
    WHERE trashed OR purged;

-- 3. Maintained managed-available object byte counters (eliminates 238k-row objects seq scan in status.sql).
CREATE TABLE checklist.object_byte_counters (
    project_key text COLLATE "C" PRIMARY KEY,
    total_bytes bigint NOT NULL DEFAULT 0 CHECK (total_bytes >= 0)
);

CREATE FUNCTION checklist.object_byte_counter_adjust(p_key text, p_delta bigint)
RETURNS void
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = checklist, pg_catalog AS $$
BEGIN
    IF p_delta > 0 THEN
        INSERT INTO checklist.object_byte_counters (project_key, total_bytes)
        VALUES (p_key, p_delta)
        ON CONFLICT (project_key)
        DO UPDATE SET total_bytes = checklist.object_byte_counters.total_bytes + EXCLUDED.total_bytes;
    ELSIF p_delta < 0 THEN
        UPDATE checklist.object_byte_counters
        SET total_bytes = total_bytes + p_delta
        WHERE project_key = p_key;
        DELETE FROM checklist.object_byte_counters
        WHERE project_key = p_key AND total_bytes = 0;
    END IF;
END
$$;
REVOKE ALL ON FUNCTION checklist.object_byte_counter_adjust(text, bigint) FROM PUBLIC;

CREATE FUNCTION checklist.object_byte_counters_changed() RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = checklist, pg_catalog AS $$
DECLARE
    old_key text;
    new_key text;
    old_bytes bigint := 0;
    new_bytes bigint := 0;
BEGIN
    IF TG_OP IN ('UPDATE', 'DELETE') AND OLD.bucket_role = 'managed' AND OLD.state = 'available' THEN
        old_key := COALESCE(OLD.project_id, '');
        old_bytes := OLD.size;
    END IF;
    IF TG_OP IN ('INSERT', 'UPDATE') AND NEW.bucket_role = 'managed' AND NEW.state = 'available' THEN
        new_key := COALESCE(NEW.project_id, '');
        new_bytes := NEW.size;
    END IF;
    IF old_key IS NOT DISTINCT FROM new_key AND old_bytes = new_bytes THEN
        RETURN NULL;
    END IF;
    IF old_key IS NOT DISTINCT FROM new_key AND old_key IS NOT NULL THEN
        PERFORM checklist.object_byte_counter_adjust(old_key, new_bytes - old_bytes);
    ELSE
        IF old_key IS NOT NULL AND new_key IS NOT NULL THEN
            IF old_key COLLATE "C" < new_key COLLATE "C" THEN
                PERFORM checklist.object_byte_counter_adjust(old_key, -old_bytes);
                PERFORM checklist.object_byte_counter_adjust(new_key, new_bytes);
            ELSE
                PERFORM checklist.object_byte_counter_adjust(new_key, new_bytes);
                PERFORM checklist.object_byte_counter_adjust(old_key, -old_bytes);
            END IF;
        ELSIF old_key IS NOT NULL THEN
            PERFORM checklist.object_byte_counter_adjust(old_key, -old_bytes);
        ELSIF new_key IS NOT NULL THEN
            PERFORM checklist.object_byte_counter_adjust(new_key, new_bytes);
        END IF;
    END IF;
    RETURN NULL;
END
$$;
REVOKE ALL ON FUNCTION checklist.object_byte_counters_changed() FROM PUBLIC;

INSERT INTO checklist.object_byte_counters (project_key, total_bytes)
SELECT COALESCE(project_id, ''), sum(size)::bigint
FROM checklist.objects
WHERE bucket_role = 'managed' AND state = 'available'
GROUP BY 1
HAVING sum(size) > 0;

CREATE TRIGGER object_byte_counters_changed
    AFTER INSERT OR UPDATE OF bucket_role, state, size, project_id OR DELETE
    ON checklist.objects
    FOR EACH ROW EXECUTE FUNCTION checklist.object_byte_counters_changed();

DO $$
DECLARE grantee text;
BEGIN
    FOR grantee IN
        SELECT DISTINCT r.rolname
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        CROSS JOIN LATERAL aclexplode(c.relacl) a
        JOIN pg_roles r ON r.oid = a.grantee
        WHERE n.nspname = 'checklist' AND c.relname = 'objects'
          AND a.privilege_type = 'SELECT'
    LOOP
        EXECUTE format(
            'GRANT SELECT ON TABLE checklist.object_byte_counters TO %I',
            grantee
        );
    END LOOP;
END $$;

-- 4. Denormalize latest status_reason onto checklist.tickets (eliminates unpruned events scans on ticket reads).
-- Extend epic_reference_masked so '-col' strips derived columns completely (key and value)
-- while unprefixed column names retain 070220 null-masking behavior (e.g. objects.retain_until).
CREATE OR REPLACE FUNCTION checklist.epic_reference_masked(doc jsonb, masked text[])
RETURNS jsonb LANGUAGE sql IMMUTABLE
SET search_path = checklist, pg_catalog AS $$
    SELECT (doc - coalesce((SELECT array_agg(substring(col FROM 2))
                            FROM unnest(masked) col WHERE left(col, 1) = '-'), ARRAY[]::text[]))
        || coalesce((SELECT jsonb_object_agg(col, 'null'::jsonb)
                     FROM unnest(masked) col WHERE left(col, 1) <> '-'), '{}'::jsonb)
$$;

ALTER TABLE checklist.tickets
    ADD COLUMN status_reason jsonb,
    ADD COLUMN status_reason_seq bigint NOT NULL DEFAULT 0;

DROP TRIGGER epic_ref_row ON checklist.tickets;
CREATE TRIGGER epic_ref_row AFTER INSERT OR UPDATE OR DELETE ON checklist.tickets
    FOR EACH ROW EXECUTE FUNCTION checklist.maintain_epic_reference_row(
        'record', '-status_reason', '-status_reason_seq'
    );

UPDATE checklist.tickets t
SET status_reason = CASE
        WHEN length(btrim(latest.payload->>'reason')) > 0 THEN jsonb_strip_nulls(jsonb_build_object(
            'text', latest.payload->>'reason',
            'actor', latest.actor,
            'actor_display', latest.payload->>'actor_display',
            'owner_proof', CASE WHEN latest.owner_proof_id IS NOT NULL THEN true END,
            'at', latest.occurred_at,
            'kind', latest.kind,
            'has_to_status_id', CASE WHEN latest.payload ? 'to_status_id' THEN true END,
            'to_status_id', latest.payload->>'to_status_id'
        ))
    END,
    status_reason_seq = latest.seq
FROM (
    SELECT DISTINCT ON (e.project_id, e.entity_id)
           e.project_id, e.entity_id, e.seq, e.actor, e.kind, e.occurred_at, e.payload, e.owner_proof_id
    FROM checklist.events e
    WHERE e.project_id IS NOT NULL AND e.entity_id IS NOT NULL
      AND e.kind IN (
          'task_transitioned', 'status_changed', 'status_remapped', 'work_claimed', 'work_released',
          'work_submitted', 'claim_revoked', 'work_released_native_closure', 'review_requested',
          'review_reject', 'human_approval_reject', 'task_completed')
    ORDER BY e.project_id, e.entity_id, e.seq DESC
) latest
WHERE t.project_id = latest.project_id AND t.id = latest.entity_id;

CREATE FUNCTION checklist.sync_ticket_status_reason() RETURNS trigger
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = checklist, pg_catalog AS $$
DECLARE
    snapshot jsonb;
BEGIN
    IF length(btrim(NEW.payload->>'reason')) > 0 THEN
        snapshot := jsonb_strip_nulls(jsonb_build_object(
            'text', NEW.payload->>'reason',
            'actor', NEW.actor,
            'actor_display', NEW.payload->>'actor_display',
            'owner_proof', CASE WHEN NEW.owner_proof_id IS NOT NULL THEN true END,
            'at', NEW.occurred_at,
            'kind', NEW.kind,
            'has_to_status_id', CASE WHEN NEW.payload ? 'to_status_id' THEN true END,
            'to_status_id', NEW.payload->>'to_status_id'
        ));
    ELSE
        snapshot := NULL;
    END IF;
    UPDATE checklist.tickets
    SET status_reason = snapshot,
        status_reason_seq = NEW.seq
    WHERE project_id = NEW.project_id
      AND id = NEW.entity_id
      AND status_reason_seq <= NEW.seq;
    RETURN NULL;
END
$$;
REVOKE ALL ON FUNCTION checklist.sync_ticket_status_reason() FROM PUBLIC;

CREATE TRIGGER sync_ticket_status_reason
    AFTER INSERT ON checklist.events
    FOR EACH ROW
    WHEN (NEW.project_id IS NOT NULL AND NEW.entity_id IS NOT NULL
          AND NEW.kind IN (
              'task_transitioned', 'status_changed', 'status_remapped', 'work_claimed', 'work_released',
              'work_submitted', 'claim_revoked', 'work_released_native_closure', 'review_requested',
              'review_reject', 'human_approval_reject', 'task_completed'))
    EXECUTE FUNCTION checklist.sync_ticket_status_reason();

-- 5. Value-only and key-only L3 reference probe split (eliminates shape-key planner fan-out).
CREATE FUNCTION checklist.epic_refs_to_values(wanted text)
RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
LANGUAGE sql STABLE AS $$
    SELECT s.source_project_id, s.source_kind, s.source_id, t.target::text
    FROM (SELECT d.id, d.target FROM checklist.epic_ref_targets d
          WHERE d.target = wanted OFFSET 0) t
    CROSS JOIN LATERAL (
        SELECT v.source_project_id::text, v.source_kind COLLATE "default" AS source_kind, v.source_id::text
        FROM checklist.epic_ref_edges e
        CROSS JOIN LATERAL (SELECT w.source_project_id, w.source_kind, w.source_id
                            FROM checklist.epic_ref_sources w WHERE w.id = e.source OFFSET 0) v
        WHERE e.target = t.id
        OFFSET 0
    ) s
$$;

CREATE FUNCTION checklist.epic_refs_to_keys(wanted text)
RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
LANGUAGE sql STABLE AS $$
    SELECT k.source_project_id::text, k.source_kind COLLATE "default" AS source_kind,
           k.source_id::text, t.target::text
    FROM (SELECT d.id, d.target FROM checklist.epic_ref_targets d
          WHERE d.target = wanted OFFSET 0) t
    JOIN checklist.epic_ref_shape_keys h ON h.target = t.id
    CROSS JOIN LATERAL (SELECT w.source_project_id, w.source_kind, w.source_id
                        FROM checklist.epic_ref_sources w WHERE w.shape = h.shape OFFSET 0) k
$$;

CREATE FUNCTION checklist.epic_refs_to_keys_if_any(wanted text)
RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
LANGUAGE plpgsql STABLE ROWS 1
SET search_path = checklist, pg_catalog AS $$
BEGIN
    IF checklist.epic_ref_reads_l3() AND EXISTS (
        SELECT 1
        FROM (SELECT d.id FROM checklist.epic_ref_targets d WHERE d.target = wanted OFFSET 0) t
        JOIN checklist.epic_ref_shape_keys h ON h.target = t.id
    ) THEN
        RETURN QUERY SELECT * FROM checklist.epic_refs_to_keys(wanted);
    END IF;
END
$$;

CREATE OR REPLACE FUNCTION checklist.epic_refs_to(wanted text)
RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
LANGUAGE sql STABLE AS $$
    SELECT * FROM checklist.epic_refs_to_values(wanted)
    UNION ALL
    SELECT * FROM checklist.epic_refs_to_keys_if_any(wanted)
$$;

-- Keep online L0 rollback dual readers in sync for epic_refs_to_values and epic_refs_to_keys.
CREATE OR REPLACE FUNCTION checklist.epic_ref_install_dual_readers() RETURNS void
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $fn$
BEGIN
    IF to_regclass('checklist.epic_incoming_refs') IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000',
            MESSAGE = 'cannot install L0 readers while epic_incoming_refs does not exist';
    END IF;
    EXECUTE $ddl$CREATE OR REPLACE FUNCTION checklist.epic_refs_to_values(wanted text)
    RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
    LANGUAGE sql STABLE AS $body$
        SELECT r.source_project_id::text, r.source_kind, r.source_id::text, r.target::text
        FROM checklist.epic_incoming_refs r WHERE r.target = wanted AND NOT (SELECT checklist.epic_ref_reads_l3())
        UNION ALL
        SELECT s.source_project_id, s.source_kind, s.source_id, t.target::text
        FROM (SELECT d.id, d.target FROM checklist.epic_ref_targets d
              WHERE d.target = wanted AND (SELECT checklist.epic_ref_reads_l3()) OFFSET 0) t
        CROSS JOIN LATERAL (
            SELECT v.source_project_id::text, v.source_kind COLLATE "default" AS source_kind, v.source_id::text
            FROM checklist.epic_ref_edges e
            CROSS JOIN LATERAL (SELECT w.source_project_id, w.source_kind, w.source_id
                                FROM checklist.epic_ref_sources w WHERE w.id = e.source OFFSET 0) v
            WHERE e.target = t.id
            OFFSET 0
        ) s
    $body$$ddl$;
    EXECUTE $ddl$CREATE OR REPLACE FUNCTION checklist.epic_refs_to_keys(wanted text)
    RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
    LANGUAGE sql STABLE AS $body$
        SELECT k.source_project_id::text, k.source_kind COLLATE "default", k.source_id::text, t.target::text
        FROM (SELECT d.id, d.target FROM checklist.epic_ref_targets d
              WHERE d.target = wanted AND (SELECT checklist.epic_ref_reads_l3()) OFFSET 0) t
        JOIN checklist.epic_ref_shape_keys h ON h.target = t.id
        CROSS JOIN LATERAL (SELECT w.source_project_id, w.source_kind, w.source_id
                            FROM checklist.epic_ref_sources w WHERE w.shape = h.shape OFFSET 0) k
    $body$$ddl$;
    EXECUTE $ddl$CREATE OR REPLACE FUNCTION checklist.epic_refs_to(wanted text)
    RETURNS TABLE (source_project_id text, source_kind text, source_id text, target text)
    LANGUAGE sql STABLE AS $body$
        SELECT * FROM checklist.epic_refs_to_values(wanted)
        UNION ALL
        SELECT * FROM checklist.epic_refs_to_keys_if_any(wanted)
    $body$$ddl$;
    EXECUTE $ddl$CREATE OR REPLACE FUNCTION checklist.epic_refs_from(kind text, source text, project text)
    RETURNS TABLE (target text) LANGUAGE sql STABLE AS $body$
        SELECT r.target::text FROM checklist.epic_incoming_refs r
        WHERE ((project IS NOT NULL AND r.source_project_id = project)
               OR (project IS NULL AND r.source_project_id IS NULL))
          AND r.source_kind = kind AND r.source_id = source AND NOT (SELECT checklist.epic_ref_reads_l3())
        UNION ALL
        SELECT (SELECT t.target::text FROM checklist.epic_ref_targets t WHERE t.id = x.target)
        FROM (SELECT v.id, v.shape FROM checklist.epic_ref_sources v
              WHERE ((project IS NOT NULL AND v.source_project_id = project)
                     OR (project IS NULL AND v.source_project_id IS NULL))
                AND v.source_kind = kind AND v.source_id = source OFFSET 0) s
        CROSS JOIN LATERAL (
            SELECT e.target FROM checklist.epic_ref_edges e WHERE e.source = s.id
            UNION ALL SELECT h.target FROM checklist.epic_ref_shape_keys h WHERE h.shape = s.shape
        ) x WHERE (SELECT checklist.epic_ref_reads_l3())
    $body$$ddl$;
END
$fn$;
