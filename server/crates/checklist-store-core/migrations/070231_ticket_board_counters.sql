-- O(1) ticket board category counters and keyset board paging indexes (CL-695).
--
-- `ticket_category_counters` stores exact live ticket counts grouped by
-- `(project_id, bucket, status_category)` for all non-purged tickets:
--   - `bucket = 'open'`:     not trashed, not archived, display_category not in ('done','canceled')
--   - `bucket = 'closed'`:   not trashed, not archived, display_category in ('done','canceled')
--   - `bucket = 'archived'`: not trashed, archived
--   - `bucket = 'trash'`:    trashed
--   - `status_category`:     normalized display category ('draft' when readiness='draft' and
--                            raw category='queued'; aliases mapped to 'active','review','done','canceled').
--
-- Maintained transactionally by triggers on `checklist.tickets` and `checklist.statuses`,
-- rebuilt by move import, and verified by `move_verify/derived.py`.
CREATE TABLE checklist.ticket_category_counters (
    project_id text COLLATE "C" NOT NULL,
    bucket text COLLATE "C" NOT NULL
        CHECK (bucket IN ('open', 'closed', 'archived', 'trash')),
    status_category text COLLATE "C" NOT NULL,
    ticket_count bigint NOT NULL DEFAULT 0 CHECK (ticket_count >= 0),
    CONSTRAINT ticket_category_counters_pk PRIMARY KEY (project_id, bucket, status_category)
);

CREATE FUNCTION checklist.ticket_counter_category(
    p_readiness text,
    p_raw_category text
) RETURNS text
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE
        WHEN p_readiness = 'draft' AND p_raw_category = 'queued' THEN 'draft'
        WHEN p_raw_category IN ('in_progress', 'working') THEN 'active'
        WHEN p_raw_category = 'in_review' THEN 'review'
        WHEN p_raw_category = 'completed' THEN 'done'
        WHEN p_raw_category = 'cancelled' THEN 'canceled'
        ELSE COALESCE(p_raw_category, 'unknown')
    END
$$;

CREATE FUNCTION checklist.ticket_counter_bucket(
    p_trashed boolean,
    p_archived boolean,
    p_display_category text
) RETURNS text
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE
        WHEN p_trashed THEN 'trash'
        WHEN p_archived THEN 'archived'
        WHEN p_display_category IN ('done', 'canceled') THEN 'closed'
        ELSE 'open'
    END
$$;

CREATE FUNCTION checklist.ticket_counter_adjust(
    p_project_id text,
    p_bucket text,
    p_category text,
    p_delta bigint
) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    IF p_delta > 0 THEN
        INSERT INTO checklist.ticket_category_counters
            (project_id, bucket, status_category, ticket_count)
        VALUES (p_project_id, p_bucket, p_category, p_delta)
        ON CONFLICT (project_id, bucket, status_category)
        DO UPDATE SET
            ticket_count = checklist.ticket_category_counters.ticket_count + EXCLUDED.ticket_count;
    ELSIF p_delta < 0 THEN
        UPDATE checklist.ticket_category_counters
        SET ticket_count = ticket_count + p_delta
        WHERE project_id = p_project_id
          AND bucket = p_bucket
          AND status_category = p_category;
        DELETE FROM checklist.ticket_category_counters
        WHERE project_id = p_project_id
          AND bucket = p_bucket
          AND status_category = p_category
          AND ticket_count = 0;
    END IF;
END
$$;

CREATE FUNCTION checklist.ticket_counter_recompute_project(
    p_project_id text
) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM checklist.ticket_category_counters
    WHERE project_id = p_project_id;
    INSERT INTO checklist.ticket_category_counters
        (project_id, bucket, status_category, ticket_count)
    SELECT t.project_id,
           checklist.ticket_counter_bucket(
               t.trashed,
               t.archived,
               checklist.ticket_counter_category(t.readiness, s.category)
           ),
           checklist.ticket_counter_category(t.readiness, s.category),
           count(*)
    FROM checklist.tickets t
    LEFT JOIN checklist.statuses s
      ON (s.project_id, s.id) = (t.project_id, t.status_id)
    WHERE t.project_id = p_project_id AND NOT t.purged
    GROUP BY 1, 2, 3;
END
$$;

CREATE FUNCTION checklist.ticket_category_counters_ticket_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    old_raw text;
    new_raw text;
    old_cat text;
    new_cat text;
    old_bucket text;
    new_bucket text;
BEGIN
    IF TG_OP IN ('UPDATE', 'DELETE') AND NOT OLD.purged THEN
        SELECT s.category INTO old_raw
        FROM checklist.statuses s
        WHERE s.project_id = OLD.project_id AND s.id = OLD.status_id;
        old_cat := checklist.ticket_counter_category(OLD.readiness, old_raw);
        old_bucket := checklist.ticket_counter_bucket(OLD.trashed, OLD.archived, old_cat);
    END IF;
    IF TG_OP IN ('INSERT', 'UPDATE') AND NOT NEW.purged THEN
        IF TG_OP = 'UPDATE' AND NOT OLD.purged AND OLD.status_id = NEW.status_id THEN
            new_raw := old_raw;
        ELSE
            SELECT s.category INTO new_raw
            FROM checklist.statuses s
            WHERE s.project_id = NEW.project_id AND s.id = NEW.status_id;
        END IF;
        new_cat := checklist.ticket_counter_category(NEW.readiness, new_raw);
        new_bucket := checklist.ticket_counter_bucket(NEW.trashed, NEW.archived, new_cat);
    END IF;
    IF old_bucket IS NOT DISTINCT FROM new_bucket AND old_cat IS NOT DISTINCT FROM new_cat THEN
        RETURN NULL;
    END IF;
    IF old_bucket IS NOT NULL AND new_bucket IS NOT NULL THEN
        IF (old_bucket COLLATE "C", old_cat COLLATE "C") < (new_bucket COLLATE "C", new_cat COLLATE "C") THEN
            PERFORM checklist.ticket_counter_adjust(OLD.project_id, old_bucket, old_cat, -1);
            PERFORM checklist.ticket_counter_adjust(NEW.project_id, new_bucket, new_cat, 1);
        ELSE
            PERFORM checklist.ticket_counter_adjust(NEW.project_id, new_bucket, new_cat, 1);
            PERFORM checklist.ticket_counter_adjust(OLD.project_id, old_bucket, old_cat, -1);
        END IF;
    ELSIF old_bucket IS NOT NULL THEN
        PERFORM checklist.ticket_counter_adjust(OLD.project_id, old_bucket, old_cat, -1);
    ELSIF new_bucket IS NOT NULL THEN
        PERFORM checklist.ticket_counter_adjust(NEW.project_id, new_bucket, new_cat, 1);
    END IF;
    RETURN NULL;
END
$$;

CREATE FUNCTION checklist.ticket_category_counters_status_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' AND OLD.category IS DISTINCT FROM NEW.category THEN
        PERFORM checklist.ticket_counter_recompute_project(NEW.project_id);
    ELSIF TG_OP = 'INSERT' AND EXISTS (
        SELECT 1 FROM checklist.tickets t
        WHERE t.project_id = NEW.project_id AND t.status_id = NEW.id AND NOT t.purged
    ) THEN
        PERFORM checklist.ticket_counter_recompute_project(NEW.project_id);
    END IF;
    RETURN NULL;
END
$$;

-- Backfill existing tickets in one grouped pass before installing triggers.
INSERT INTO checklist.ticket_category_counters
    (project_id, bucket, status_category, ticket_count)
SELECT t.project_id,
       checklist.ticket_counter_bucket(
           t.trashed,
           t.archived,
           checklist.ticket_counter_category(t.readiness, s.category)
       ),
       checklist.ticket_counter_category(t.readiness, s.category),
       count(*)
FROM checklist.tickets t
LEFT JOIN checklist.statuses s
  ON (s.project_id, s.id) = (t.project_id, t.status_id)
WHERE NOT t.purged
GROUP BY 1, 2, 3;

CREATE TRIGGER ticket_category_counters_ticket_changed
    AFTER INSERT OR UPDATE OF status_id, readiness, archived, trashed, purged OR DELETE
    ON checklist.tickets
    FOR EACH ROW EXECUTE FUNCTION checklist.ticket_category_counters_ticket_changed();

CREATE TRIGGER ticket_category_counters_status_changed
    AFTER INSERT OR UPDATE OF category
    ON checklist.statuses
    FOR EACH ROW EXECUTE FUNCTION checklist.ticket_category_counters_status_changed();

-- Keyset paging indexes for owner/web ticket boards and O(1) owner inbox counts.
CREATE INDEX tickets_board_status_order_idx
    ON checklist.tickets (
        project_id,
        archived,
        status_id,
        (readiness = 'draft'),
        COALESCE(sort_order, 1),
        created_at NULLS FIRST,
        key COLLATE checklist.ticket_label_order,
        id COLLATE "C"
    )
    WHERE NOT purged AND NOT trashed;

CREATE INDEX tickets_board_updated_idx
    ON checklist.tickets (
        project_id,
        archived,
        updated_at DESC NULLS LAST,
        id COLLATE "C" DESC
    )
    WHERE NOT purged AND NOT trashed;

CREATE INDEX tickets_board_manual_idx
    ON checklist.tickets (
        project_id,
        archived,
        COALESCE(sort_order, 1),
        created_at NULLS FIRST,
        key COLLATE checklist.ticket_label_order,
        id COLLATE "C"
    )
    WHERE NOT purged AND NOT trashed;

CREATE INDEX triages_board_order_idx
    ON checklist.triages (
        project_id,
        archived,
        name COLLATE checklist.ticket_label_order,
        id COLLATE "C"
    );

CREATE INDEX tickets_human_assigned_idx
    ON checklist.tickets (project_id, status_id)
    WHERE NOT archived AND NOT trashed AND NOT purged
      AND (
          assigned_owner
          OR details->>'planned_assignee' = 'human'
          OR details->'planned_assignee'->>'kind' = 'human'
          OR details->>'assignee' = 'human'
      );

CREATE INDEX human_requests_outstanding_idx
    ON checklist.human_requests (project_id)
    WHERE state NOT IN ('answered', 'canceled', 'cancelled', 'superseded', 'resolved');

-- Propagate read and trigger write access to every role that reads or writes `checklist.tickets`
-- (including production's `api` and `recovery` roles).
DO $$
DECLARE grantee text;
BEGIN
    FOR grantee IN
        SELECT DISTINCT r.rolname
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        CROSS JOIN LATERAL aclexplode(c.relacl) a
        JOIN pg_roles r ON r.oid = a.grantee
        WHERE n.nspname = 'checklist' AND c.relname = 'tickets'
          AND a.privilege_type = 'SELECT'
    LOOP
        EXECUTE format(
            'GRANT SELECT ON TABLE checklist.ticket_category_counters TO %I',
            grantee
        );
    END LOOP;
    FOR grantee IN
        SELECT DISTINCT r.rolname
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        CROSS JOIN LATERAL aclexplode(c.relacl) a
        JOIN pg_roles r ON r.oid = a.grantee
        WHERE n.nspname = 'checklist' AND c.relname = 'tickets'
          AND a.privilege_type IN ('INSERT', 'UPDATE', 'DELETE')
    LOOP
        EXECUTE format(
            'GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE checklist.ticket_category_counters TO %I',
            grantee
        );
    END LOOP;
END $$;
