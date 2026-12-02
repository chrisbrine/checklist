-- Keep frozen plans and capture receipts in the existing media record graph.
CREATE TRIGGER keep_media_intake_evidence
    BEFORE UPDATE ON checklist.media_records FOR EACH ROW
    WHEN (OLD.family IN ('media_intake_plan', 'media_intake_chunk', 'media_round_manifest_page'))
    EXECUTE FUNCTION checklist.keep_media_evidence();

CREATE INDEX media_intake_round_heads_idx
    ON checklist.media_records(project_id, round_id, id) WHERE family = 'media_intake';
CREATE INDEX media_publication_items_order_idx
    ON checklist.media_records(project_id, round_id, storage_order, id) WHERE family = 'media_item';
CREATE INDEX media_publication_items_id_idx
    ON checklist.media_records(project_id, round_id, id COLLATE "C") INCLUDE (storage_order)
    WHERE family = 'media_item';
CREATE UNIQUE INDEX media_publication_manifest_pages_idx
    ON checklist.media_records(project_id, round_id, (details->>'manifest_id'), ((details->>'ordinal')::bigint))
    WHERE family = 'media_round_manifest_page';

-- End new GET admissions when the target loses its original. Leave the reader
-- hold in place for transfers that the edge admitted before the change.
CREATE FUNCTION checklist.close_media_original_grants() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.ref_kind = 'media_item_target' AND OLD.representation = 'original' AND OLD.active
       AND (TG_OP = 'DELETE' OR NOT NEW.active OR OLD.project_id IS DISTINCT FROM NEW.project_id
            OR OLD.object_id <> NEW.object_id OR OLD.ref_id <> NEW.ref_id
            OR OLD.representation <> NEW.representation OR OLD.ref_kind <> NEW.ref_kind
            OR OLD.ticket_id IS DISTINCT FROM NEW.ticket_id) THEN
        UPDATE checklist.transfer_grants g SET expires_at = g.created_at + interval '1 microsecond'
        FROM checklist.storage_holds h
        WHERE h.id = g.hold_id AND h.project_id = OLD.project_id AND h.object_id = OLD.object_id
          AND h.state = 'active'
          AND h.details->>'media_target_id' = OLD.ref_id AND g.expires_at > clock_timestamp();
    END IF;
    RETURN NULL;
END;
$$;

CREATE TRIGGER close_media_original_grants
    AFTER UPDATE OR DELETE ON checklist.object_references
    FOR EACH ROW EXECUTE FUNCTION checklist.close_media_original_grants();

-- An accepted publish can outlive the review cursor. The application callback
-- runs in a rolled-back savepoint; pin from the actual enqueue transaction.
CREATE INDEX media_publication_snapshot_scope_idx
    ON checklist.query_snapshots(scope_sha256, query_sha256);
CREATE INDEX media_publication_operation_scope_idx
    ON checklist.operations ((intent->'_publication_pages'->>'query'))
    WHERE method='media_round_publish' AND intent ? '_publication_pages';

CREATE FUNCTION checklist.retain_media_publication_selection() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    selection jsonb := NEW.intent->'_publication_pages';
    scope_digest bytea := decode(selection->>'scope', 'hex');
    query_digest bytea := decode(selection->>'query', 'hex');
    preview_expires timestamptz := to_timestamp((selection->>'preview_expires_at')::bigint);
    expected_pages bigint := (selection->>'pages')::bigint;
    available bigint;
    protect_until timestamptz;
BEGIN
    IF TG_OP='UPDATE' AND OLD.state IN ('queued','running') AND NEW.state IN ('queued','running') THEN
        RETURN NEW;
    END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended(selection->>'query', 308));
    IF NEW.state='queued' THEN
        -- These are the exact signed chain ordinals, even if the owner has
        -- since appended newer pages to the same review window.
        SELECT count(*) INTO available FROM (
            SELECT snapshot.id FROM generate_series(0::bigint,expected_pages-1) ordinal
            JOIN checklist.query_snapshots snapshot ON snapshot.id=
                encode(substring(sha256(query_digest || substring(int8send(ordinal) from 5)) for 16),'hex')::uuid
            WHERE snapshot.scope_sha256=scope_digest AND snapshot.query_sha256=query_digest
                AND snapshot.expires_at>statement_timestamp()
            FOR UPDATE OF snapshot
        ) intact;
        IF available IS DISTINCT FROM expected_pages THEN
            RAISE EXCEPTION 'media publication selection expired';
        END IF;
    END IF;
    SELECT CASE WHEN bool_or(state IN ('queued','running')) THEN 'infinity'::timestamptz
        ELSE GREATEST(preview_expires, max(interruption_replay_until) FILTER (WHERE recoverable)) END
    INTO protect_until FROM checklist.operations
    WHERE method='media_round_publish' AND intent ? '_publication_pages'
        AND intent->'_publication_pages'->>'query'=selection->>'query';
    UPDATE checklist.query_snapshots SET expires_at=protect_until
    WHERE scope_sha256=scope_digest AND query_sha256=query_digest
        AND expires_at IS DISTINCT FROM protect_until;
    RETURN NEW;
END;
$$;

CREATE TRIGGER retain_media_publication_selection
    AFTER INSERT OR UPDATE OF state, recoverable, interruption_replay_until ON checklist.operations
    FOR EACH ROW WHEN (NEW.method='media_round_publish' AND NEW.intent ? '_publication_pages')
    EXECUTE FUNCTION checklist.retain_media_publication_selection();
