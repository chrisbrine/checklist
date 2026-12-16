-- CL-698: the storage-job reference match reads only items of retained jobs, but the
-- 070221 token index held every item, and 98 % of production's 1.72 M items belong to
-- ticket_object_delete jobs. Their descriptors name the ticket, attachment and note IDs a
-- purge proof targets, so the probe fetched those items and each item's job only to drop
-- them. Each item now records whether its job is retained, and the token index holds only
-- those items.
SET LOCAL search_path TO checklist, pg_catalog;
SET LOCAL maintenance_work_mem = '256MB';

-- Whether the reference match reads this item: false exactly when its job is of a kind
-- the match leaves out (`job_edges.sql`). The default fills existing rows without a
-- rewrite. The update below sets the retained ones, and the trigger sets every later row.
ALTER TABLE storage_job_items ADD COLUMN reference_match boolean NOT NULL DEFAULT false;

-- Set from the item's job on every insert and on every update that names the job or the
-- flag, so no writer can store another value. Only a statement that writes an item before
-- its job leaves the job invisible here. Such an item counts as read, which costs the match
-- one probe and never misses an edge, because the match also checks each item's job kind.
CREATE FUNCTION storage_job_item_reference_match() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    NEW.reference_match := NOT EXISTS (
        SELECT FROM checklist.storage_jobs
        WHERE id = NEW.job_id AND kind IN ('ticket_object_delete', 'ticket_cleanup_pass'));
    RETURN NEW;
END
$$;
CREATE TRIGGER storage_job_item_reference_match
    BEFORE INSERT OR UPDATE OF job_id, reference_match ON storage_job_items
    FOR EACH ROW EXECUTE FUNCTION storage_job_item_reference_match();

-- A job's kind decides its items' flag, so a kind change sets them again.
CREATE FUNCTION storage_job_kind_reference_match() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    UPDATE checklist.storage_job_items SET reference_match = reference_match
    WHERE job_id = NEW.id;
    RETURN NULL;
END
$$;
CREATE TRIGGER storage_job_kind_reference_match
    AFTER UPDATE OF kind ON storage_jobs
    FOR EACH ROW WHEN (OLD.kind IS DISTINCT FROM NEW.kind)
    EXECUTE FUNCTION storage_job_kind_reference_match();

-- The old index is not kept up to date for the update below.
DROP INDEX storage_job_items_reference_idx;

-- About 27 k of production's 1.72 M items. Each retained job's items are found through
-- the primary key; one statement would hash-join every item instead.
DO $$
DECLARE
    job text;
BEGIN
    FOR job IN SELECT id FROM checklist.storage_jobs
               WHERE kind NOT IN ('ticket_object_delete', 'ticket_cleanup_pass') LOOP
        UPDATE checklist.storage_job_items SET reference_match = true WHERE job_id = job;
    END LOOP;
END
$$;

-- Only the items the match reads. The build reads the table once and tokenizes only them.
CREATE INDEX storage_job_items_reference_idx ON storage_job_items
    USING gin (reference_tokens(descriptor)) WHERE reference_match;
