-- O(1) event fence counters and targeted partial indexes for non-board reads (CL-691 B3).
--
-- `event_fence_counters` stores monotonic per-(project_id, family) sequence watermarks and
-- exact retained row counts:
--   - `project_id = ''` represents installation-wide (`events.project_id IS NULL`) events.
--   - `family = ''` aggregates every event for that `project_id` regardless of `entity_kind`
--     (including NULL-kind Swift-era imports), serving capture fences and diagnostics counts.
--   - Non-empty `family` matches `events.entity_kind`, serving typed cursor/head/received fences
--     and caching validators without touching monthly `events` partitions.
--
-- Maintained transactionally in `checklist-store-events` (`write_events`), updated on Epic
-- event deletion and monthly partition retirement, and populated by move import.
CREATE TABLE checklist.event_fence_counters (
    project_id text COLLATE "C" NOT NULL,
    family text COLLATE "C" NOT NULL,
    max_seq bigint NOT NULL DEFAULT 0 CHECK (max_seq >= 0),
    project_max_seq bigint NOT NULL DEFAULT 0 CHECK (project_max_seq >= 0),
    owner_max_seq bigint NOT NULL DEFAULT 0 CHECK (owner_max_seq >= 0),
    event_count bigint NOT NULL DEFAULT 0 CHECK (event_count >= 0),
    CONSTRAINT event_fence_counters_pk PRIMARY KEY (project_id, family),
    CHECK (project_max_seq <= owner_max_seq AND owner_max_seq <= max_seq)
);

-- Covers `family = ''` reads (installation-wide event counts and board capture fences).
CREATE INDEX event_fence_counters_all_family_idx
    ON checklist.event_fence_counters (project_id)
    INCLUDE (max_seq, event_count)
    WHERE family = '';

-- Backfill typed families via `events_kind_scope_idx`, skipping NULL-kind legacy history.
INSERT INTO checklist.event_fence_counters
    (project_id, family, max_seq, project_max_seq, owner_max_seq, event_count)
SELECT COALESCE(project_id, ''),
       entity_kind,
       max(seq),
       COALESCE(max(seq) FILTER (WHERE visibility = 'project'), 0),
       COALESCE(max(seq) FILTER (WHERE visibility IN ('project', 'owner')), 0),
       count(*)
FROM checklist.events
WHERE entity_kind IS NOT NULL AND entity_kind <> ''
GROUP BY 1, 2;

-- Backfill `family = ''` using `events_scope_idx` for totals/heads plus one newest-first
-- probe per project on `events_scope_newest_idx` for visibility heads.
WITH scopes AS (
    SELECT COALESCE(project_id, '') AS project_id,
           max(seq) AS max_seq,
           count(*) AS event_count
    FROM checklist.events
    GROUP BY 1
)
INSERT INTO checklist.event_fence_counters
    (project_id, family, max_seq, project_max_seq, owner_max_seq, event_count)
SELECT s.project_id,
       '',
       s.max_seq,
       COALESCE(
           CASE WHEN s.project_id = '' THEN
               (SELECT e.seq FROM checklist.events e
                WHERE e.project_id IS NULL AND e.visibility = 'project'
                ORDER BY e.project_id, -e.seq LIMIT 1)
           ELSE
               (SELECT e.seq FROM checklist.events e
                WHERE e.project_id = s.project_id AND e.visibility = 'project'
                ORDER BY -e.seq LIMIT 1)
           END, 0),
       COALESCE(
           CASE WHEN s.project_id = '' THEN
               (SELECT e.seq FROM checklist.events e
                WHERE e.project_id IS NULL AND e.visibility IN ('project', 'owner')
                ORDER BY e.project_id, -e.seq LIMIT 1)
           ELSE
               (SELECT e.seq FROM checklist.events e
                WHERE e.project_id = s.project_id AND e.visibility IN ('project', 'owner')
                ORDER BY -e.seq LIMIT 1)
           END, 0),
       s.event_count
FROM scopes s;

-- Propagate write access to every role that can already insert into `checklist.events`
-- (notably the private recovery worker on existing installations).
DO $$
DECLARE grantee text;
BEGIN
    FOR grantee IN
        SELECT DISTINCT r.rolname
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        CROSS JOIN LATERAL aclexplode(c.relacl) a
        JOIN pg_roles r ON r.oid = a.grantee
        WHERE n.nspname = 'checklist' AND c.relname = 'events'
          AND a.privilege_type = 'INSERT'
    LOOP
        EXECUTE format(
            'GRANT INSERT, UPDATE ON TABLE checklist.event_fence_counters TO %I',
            grantee
        );
    END LOOP;
END $$;

-- F12: partial indexes for message pickup, history hydration/events, and request search.
CREATE INDEX messages_pickup_order_idx
    ON checklist.messages (project_id, storage_order)
    WHERE pickup_pending;

CREATE INDEX messages_delivery_omissions_idx
    ON checklist.messages (project_id, storage_order)
    WHERE (details ? 'delivery_omissions');

CREATE INDEX messages_epic_idx
    ON checklist.messages (project_id, epic_id, id)
    WHERE epic_id IS NOT NULL;

CREATE INDEX messages_conversation_idx
    ON checklist.messages (project_id, conversation_id, id)
    WHERE conversation_id IS NOT NULL;

CREATE INDEX messages_human_request_idx
    ON checklist.messages (project_id, ((details->>'human_request_id') COLLATE "C"))
    WHERE (details->>'human_request_id') IS NOT NULL;

-- F13: partial index for live sessions by machine.
CREATE INDEX sessions_live_machine_idx
    ON checklist.sessions (machine_id, id)
    WHERE ended_at IS NULL;

-- F14: non-partial source index mirroring `relations_target_idx` so non-active
-- (`unresolved` / all-state) lookups and `UNION ALL` rewrites never seq-scan `relations`.
CREATE INDEX relations_source_idx
    ON checklist.relations (project_id, source_task_id, relation, state);
