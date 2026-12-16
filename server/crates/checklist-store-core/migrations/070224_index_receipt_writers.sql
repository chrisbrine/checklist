-- CL-682: a closed-ticket purge matches every receipt at a snapshot before the corpus
-- fence, and under the fence rereads only the receipts that can differ from that match:
-- those whose command or operation rows a transaction the snapshot could not see wrote.
-- Such a writer's ID is at or above the snapshot's xmin. A row's xmin column cannot be
-- indexed, so each row keeps its last writer in an indexed column instead.
--
-- A sequence number would not do. A writer can draw a number before the snapshot and
-- commit after it, below any mark the match could record. A transaction ID is fixed by
-- what the snapshot can see.
SET LOCAL search_path TO checklist, pg_catalog;

-- The transaction that last inserted or updated the row. The default fills existing rows
-- without a rewrite. Their writers committed before this migration, so every later
-- snapshot sees them, and 0 is below every later snapshot's xmin.
ALTER TABLE commands ADD COLUMN write_xid xid8 NOT NULL DEFAULT '0';
ALTER TABLE operations ADD COLUMN write_xid xid8 NOT NULL DEFAULT '0';

-- Set on every insert and update, so no writer can store another value. A subtransaction
-- records its top-level transaction, which the snapshot sees exactly when it sees the
-- subtransaction's committed rows.
CREATE FUNCTION record_write_xid() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    NEW.write_xid := pg_current_xact_id();
    RETURN NEW;
END
$$;
CREATE TRIGGER commands_write_xid BEFORE INSERT OR UPDATE ON commands
    FOR EACH ROW EXECUTE FUNCTION record_write_xid();
CREATE TRIGGER operations_write_xid BEFORE INSERT OR UPDATE ON operations
    FOR EACH ROW EXECUTE FUNCTION record_write_xid();

-- The reread under the fence reads only rows at or above a recent horizon.
CREATE INDEX commands_write_xid_idx ON commands (write_xid);
CREATE INDEX operations_write_xid_idx ON operations (write_xid);
