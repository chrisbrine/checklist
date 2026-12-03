CREATE TRIGGER keep_media_decision_evidence
    BEFORE UPDATE ON checklist.media_records FOR EACH ROW
    WHEN (OLD.family IN ('media_owner_decision','media_rework_link','media_context_reconciliation','media_bulk_operation','media_bulk_chunk'))
    EXECUTE FUNCTION checklist.keep_media_evidence();

CREATE INDEX media_decision_order_idx ON checklist.media_records(project_id,round_id,storage_order,id)
    WHERE family='media_owner_decision';
CREATE INDEX media_follow_up_decision_idx ON checklist.media_records(project_id,(details->>'decision_id'),storage_order)
    WHERE family='media_rework_link';
CREATE INDEX media_owned_round_idx ON checklist.media_records(project_id,round_id,id) WHERE round_id IS NOT NULL;
CREATE INDEX media_owned_item_idx ON checklist.media_records(project_id,item_id,id) WHERE item_id IS NOT NULL;

CREATE INDEX media_bulk_successors_idx ON checklist.media_records(project_id,round_id,(details->>'supersedes_operation_id'))
    WHERE family='media_bulk_operation';

-- Private media deletion progress lives in the existing storage job and its
-- ordered items, one unfinished journal per round.
CREATE UNIQUE INDEX media_deletion_head_idx ON checklist.storage_jobs(project_id,media_round_id)
    WHERE cause='media_round_delete' AND state IN ('preparing','deleting');

-- Read membership from the staged witnesses without loading their bodies.
CREATE FUNCTION checklist.media_deletion_source(section text, descriptor jsonb)
RETURNS checklist.entity_id LANGUAGE sql IMMUTABLE STRICT AS $$
    SELECT checklist.epic_reference_source_id(
        CASE section
            WHEN 'delete_records' THEN 'media_records'
            WHEN 'delete_attachments' THEN 'attachments'
            WHEN 'kept_attachments' THEN 'attachments'
            WHEN 'delete_captures' THEN CASE WHEN descriptor->>'family'='Hold' THEN 'storage_holds' END
        END,'record',
        CASE WHEN section='kept_attachments' THEN jsonb_set('{}','{id}',descriptor->'attachment_id')
             ELSE descriptor END)
$$;

CREATE VIEW checklist.media_deletion_journal_members AS
SELECT job_id,section,
    (CASE WHEN section='kept_attachments' THEN descriptor->>'attachment_id'
          ELSE descriptor->>'id' END) COLLATE "C" AS id,
    CASE section
        WHEN 'delete_records' THEN descriptor->>'family'
        WHEN 'delete_captures' THEN
            CASE WHEN descriptor->>'family'='Hold' THEN 'storage_hold' ELSE 'storage_job' END
        ELSE 'attachment'
    END AS kind,
    section<>'kept_attachments' AND
        (section<>'delete_attachments' OR descriptor->'task_id'='null'::jsonb) AS target,
    checklist.media_deletion_source(section,descriptor) COLLATE "C" AS source_id
FROM checklist.storage_job_items
WHERE section IN ('delete_records','delete_attachments','delete_captures','kept_attachments')
  AND descriptor->>'borrowed' IS DISTINCT FROM 'true';

CREATE INDEX media_deletion_source_idx ON checklist.storage_job_items(job_id,
    (checklist.media_deletion_source(section,descriptor) COLLATE "C"))
WHERE section IN ('delete_records','delete_attachments','delete_captures','kept_attachments')
  AND descriptor->>'borrowed' IS DISTINCT FROM 'true';

CREATE INDEX media_deletion_member_idx ON checklist.storage_job_items(job_id,
    ((CASE WHEN section='kept_attachments' THEN descriptor->>'attachment_id'
           ELSE descriptor->>'id' END) COLLATE "C"))
WHERE section IN ('delete_records','delete_attachments','delete_captures','kept_attachments')
  AND descriptor->>'borrowed' IS DISTINCT FROM 'true';

ALTER TABLE checklist.commands ADD COLUMN media_redaction_job_id checklist.entity_id
    REFERENCES checklist.storage_jobs(id);

-- Payloads can be shared by restored history. Delete an exact candidate only
-- when no current FK points at it. payload_parts belongs to the payload.
CREATE FUNCTION checklist.discard_media_payloads(ids uuid[]) RETURNS void
LANGUAGE plpgsql SET search_path=checklist,pg_catalog AS $$
DECLARE
    owner record;
    predicates text[] := ARRAY[]::text[];
BEGIN
    FOR owner IN
        SELECT DISTINCT n.nspname,c.relname,a.attname
        FROM pg_constraint f JOIN pg_class c ON c.oid=f.conrelid
        JOIN pg_namespace n ON n.oid=c.relnamespace
        JOIN pg_attribute a ON (a.attrelid,a.attnum)=(c.oid,f.conkey[1])
        WHERE f.contype='f' AND f.confrelid='checklist.payloads'::regclass
          AND cardinality(f.conkey)=1 AND f.conrelid<>'checklist.payload_parts'::regclass
    LOOP
        predicates := array_append(predicates,format(
            'NOT EXISTS (SELECT FROM %I.%I r WHERE r.%I=p.id)',owner.nspname,owner.relname,owner.attname
        ));
    END LOOP;
    EXECUTE 'DELETE FROM checklist.payloads p WHERE p.id=ANY($1) AND '
        || COALESCE(array_to_string(predicates,' AND '),'true') USING ids;
END;
$$;
