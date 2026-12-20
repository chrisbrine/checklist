-- CL-798: an event's identity (id, seq, occurred_at) never changes once written. event_ids
-- reserves the identity, seq orders the log, and occurred_at places the row in its monthly
-- partition. No writer changes them; this guard makes that a rule. Without it, an UPDATE that
-- moved a row to another partition would run as a DELETE on the old partition plus an INSERT
-- on the new one: since 070251 a row-level DELETE on events is no longer indexed (the
-- statement trigger epic_ref_gone sees only DELETE statements on the parent), so the old
-- source's references would stay behind.
-- A statement trigger on the parent refuses any UPDATE that names one of the three columns,
-- even with an unchanged value. A row can only move partitions through the parent (an UPDATE
-- of a partition must keep the row inside that partition's bounds). Unlike a row trigger,
-- which would fetch and lock every updated row before checking its column list (one more WAL
-- record per row), it costs nothing on inserts, deletes and the existing updates (payload,
-- visibility and entity scrubs). Creating it touches only the catalog of events.
SET LOCAL search_path TO checklist, pg_catalog;

CREATE OR REPLACE FUNCTION refuse_event_identity_change() RETURNS trigger
LANGUAGE plpgsql SET search_path = checklist, pg_catalog AS $$
BEGIN
    RAISE EXCEPTION USING ERRCODE = '23514', MESSAGE = 'event identity is immutable';
END
$$;

DROP TRIGGER IF EXISTS event_identity_immutable ON events;
CREATE TRIGGER event_identity_immutable BEFORE UPDATE OF id, seq, occurred_at ON events
    FOR EACH STATEMENT EXECUTE FUNCTION refuse_event_identity_change();
