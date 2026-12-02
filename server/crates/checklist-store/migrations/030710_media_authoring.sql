-- Keep the canonical media table and the shared bounded payload store.
ALTER TABLE checklist.media_records
    ADD COLUMN storage_order bigint NOT NULL DEFAULT nextval('checklist.record_storage_order');

CREATE INDEX media_round_order_idx
    ON checklist.media_records(project_id, authored_at, id) WHERE family = 'media_round';
CREATE INDEX media_round_task_order_idx
    ON checklist.media_records(project_id, task_id, authored_at, id) WHERE family = 'media_round';
CREATE INDEX media_type_storage_order_idx
    ON checklist.media_records(project_id, storage_order) WHERE family = 'media_review_type';

-- Heads move on their mutable parent. An immutable row never changes in place.
-- Round deletion owns physical removal of the graph.
CREATE FUNCTION checklist.keep_media_evidence() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW IS DISTINCT FROM OLD THEN
        RAISE EXCEPTION 'immutable media evidence';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER keep_media_evidence
    BEFORE UPDATE ON checklist.media_records FOR EACH ROW
    WHEN (OLD.family IN ('media_review_type_revision', 'media_review_context',
        'media_candidate', 'media_item_target', 'media_round_manifest', 'media_suggestion'))
    EXECUTE FUNCTION checklist.keep_media_evidence();
