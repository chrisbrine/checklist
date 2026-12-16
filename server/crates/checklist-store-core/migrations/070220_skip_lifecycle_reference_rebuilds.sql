-- CL-693: do not rebuild a row's Epic-reference tokens when an update cannot
-- change them, and leave server lifecycle values out of the index.
--
-- Closing a ticket sets objects.retain_until on each of its managed objects.
-- Each of those updates re-indexed the whole object row, so completing a
-- ticket with many attachments ran past the statement timeout (CL-532).
-- retain_until is server-computed lifecycle metadata (closed_at + closed_days)
-- and is never a reference. Its value is now masked out of the object's
-- reference document; the column name stays, like every other column name.
SET LOCAL search_path TO checklist, pg_catalog;
-- The server writes in UTC, so the indexed timestamp text is UTC. The backfill
-- below renders retain_until the same way, whatever the migrating session's zone.
SET LOCAL TIME ZONE 'UTC';

-- A row document with its masked lifecycle columns read as null.
CREATE FUNCTION epic_reference_masked(doc jsonb, masked text[])
RETURNS jsonb LANGUAGE sql IMMUTABLE
SET search_path = checklist, pg_catalog AS $$
    SELECT doc || coalesce((SELECT jsonb_object_agg(column_name, 'null'::jsonb)
                            FROM unnest(masked) column_name), '{}'::jsonb)
$$;

-- The parts of a record document that can be tokens: its keys and string
-- values. Numbers and booleans read as null, because they never are.
CREATE FUNCTION epic_reference_token_shape(doc jsonb)
RETURNS jsonb LANGUAGE sql IMMUTABLE
SET search_path = checklist, pg_catalog AS $$
    SELECT coalesce(jsonb_object_agg(item.key, CASE
        WHEN jsonb_typeof(item.value) IN ('number','boolean') THEN 'null'::jsonb
        ELSE item.value END), '{}'::jsonb)
    FROM jsonb_each(doc) item
$$;

-- Trigger arguments: the source kind, then the lifecycle columns of the table
-- whose values are masked. A record update that keeps its source, project and
-- token shape keeps its index rows as they are. A row with a detached payload
-- (its tokens live there) or an oversized document (it is unproven and its
-- writes recheck retired targets) is always re-indexed.
CREATE OR REPLACE FUNCTION maintain_epic_reference_row() RETURNS trigger LANGUAGE plpgsql
SET search_path = checklist, pg_catalog AS $$
DECLARE
    kind text := CASE WHEN TG_TABLE_NAME='events' OR TG_ARGV[0]='event' THEN 'event' ELSE 'record' END;
    masked text[] := coalesce(TG_ARGV[1:TG_NARGS-1], ARRAY[]::text[]);
    before_row jsonb;
    after_row jsonb;
    before_source entity_id;
    after_source entity_id;
    before_project entity_id;
    after_project entity_id;
BEGIN
    IF TG_OP <> 'INSERT' THEN
        before_row := epic_reference_masked(to_jsonb(OLD), masked);
        before_source := epic_reference_source_id(TG_TABLE_NAME, kind, before_row);
        before_project := before_row->>CASE WHEN TG_TABLE_NAME='projects' THEN 'id' ELSE 'project_id' END;
    END IF;
    IF TG_OP = 'DELETE' THEN
        PERFORM index_epic_reference_source(kind, before_source, before_project, NULL);
        RETURN NULL;
    END IF;
    after_row := epic_reference_masked(to_jsonb(NEW), masked);
    after_source := epic_reference_source_id(TG_TABLE_NAME, kind, after_row);
    after_project := after_row->>CASE WHEN TG_TABLE_NAME='projects' THEN 'id' ELSE 'project_id' END;
    IF TG_OP = 'UPDATE' THEN
        IF before_source IS DISTINCT FROM after_source OR before_project IS DISTINCT FROM after_project THEN
            PERFORM index_epic_reference_source(kind, before_source, before_project, NULL);
        ELSIF kind = 'record'
            AND after_row->>'payload_id' IS NULL AND after_row->>'form_payload_id' IS NULL
            AND octet_length(before_row::text) <= 2000000 AND octet_length(after_row::text) <= 2000000
            AND epic_reference_token_shape(before_row) = epic_reference_token_shape(after_row) THEN
            RETURN NULL;
        END IF;
    END IF;
    PERFORM index_epic_reference_source(kind, after_source, after_project, epic_reference_document(kind, after_row));
    RETURN NULL;
END
$$;

DROP TRIGGER epic_ref_row ON objects;
CREATE TRIGGER epic_ref_row AFTER INSERT OR UPDATE OR DELETE ON objects
    FOR EACH ROW EXECUTE FUNCTION maintain_epic_reference_row('record', 'retain_until');

-- The retention fence on a new live reference or hold locks the objects it
-- covers. A hold on an attachment found them by testing every object against
-- its references, a scan of the whole objects table on each hold. Collect the
-- covered IDs through the reference index and lock them by primary key.
CREATE OR REPLACE FUNCTION fence_retention_reference() RETURNS trigger
LANGUAGE plpgsql SET search_path = pg_catalog, checklist AS $$
DECLARE
    held_attachment entity_id;
    held_project entity_id;
    covered uuid[];
    target record;
BEGIN
    IF TG_TABLE_NAME <> 'object_references' THEN
        IF NEW.state <> 'active' THEN RETURN NEW; END IF;
        held_attachment := NEW.attachment_id;
        held_project := NEW.project_id;
    ELSIF NOT NEW.active THEN
        RETURN NEW;
    END IF;
    covered := ARRAY(
        SELECT NEW.object_id WHERE NEW.object_id IS NOT NULL
        UNION
        SELECT r.object_id FROM object_references r
        WHERE held_attachment IS NOT NULL AND r.project_id = held_project
          AND r.ref_kind = 'attachment' AND r.ref_id = held_attachment AND r.active);
    FOR target IN SELECT o.id, o.state FROM objects o WHERE o.id = ANY(covered) ORDER BY o.id FOR SHARE LOOP
        IF target.state IN ('trash_pending','expired')
           OR (TG_TABLE_NAME = 'object_references' AND target.state = 'trashed')
           OR EXISTS (SELECT FROM object_removal_intents i WHERE i.object_id = target.id
                        AND (i.state = 'admitted' OR i.release_dispatched_at IS NOT NULL)) THEN
            RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'object removal already admitted';
        END IF;
    END LOOP;
    RETURN NEW;
END
$$;

-- Drop the retain_until values already indexed, under the exclusive fence
-- that every index rebuild takes. A value stays when another column of the
-- same object carries the same text. retain_until is only ever set for a
-- managed ticket object, which always has a project.
SELECT singleton FROM epic_reference_fence WHERE singleton FOR UPDATE;
DELETE FROM epic_incoming_refs e
USING objects o
CROSS JOIN LATERAL (SELECT to_jsonb(o) AS doc) row_doc
WHERE o.retain_until IS NOT NULL AND o.project_id IS NOT NULL
  AND e.source_project_id = o.project_id
  AND e.source_kind = 'record'
  AND e.source_id = epic_reference_source_id('objects', 'record', row_doc.doc)
  AND e.target = (row_doc.doc->>'retain_until') COLLATE "C"
  AND NOT EXISTS (
      SELECT FROM jsonb_each(row_doc.doc - 'retain_until') other
      WHERE other.key = e.target
         OR (jsonb_typeof(other.value) = 'string' AND (other.value #>> '{}') = e.target));
