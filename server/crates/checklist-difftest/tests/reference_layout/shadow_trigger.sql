-- CL-712 oracle only: a second row trigger on every table that carries
-- epic_ref_row. It repeats maintain_epic_reference_row (070220) and indexes the
-- same rows into every compact layout, so each layout can be compared with
-- epic_incoming_refs after every statement.
CREATE FUNCTION refproto.maintain_row() RETURNS trigger LANGUAGE plpgsql
SET search_path = checklist, pg_catalog AS $$
DECLARE
    kind text := CASE WHEN TG_TABLE_NAME='events' OR TG_ARGV[0]='event' THEN 'event' ELSE 'record' END;
    masked text[] := coalesce(TG_ARGV[1:TG_NARGS-1], ARRAY[]::text[]);
    layouts text[] := ARRAY['l0_current','l1_edges','l2_arrays','l3_shape_edges','l4_shape_arrays'];
    layout text;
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
    IF TG_OP <> 'DELETE' THEN
        after_row := epic_reference_masked(to_jsonb(NEW), masked);
        after_source := epic_reference_source_id(TG_TABLE_NAME, kind, after_row);
        after_project := after_row->>CASE WHEN TG_TABLE_NAME='projects' THEN 'id' ELSE 'project_id' END;
    END IF;
    FOREACH layout IN ARRAY layouts LOOP
        IF TG_OP = 'DELETE' OR (TG_OP = 'UPDATE' AND (before_source IS DISTINCT FROM after_source
                OR before_project IS DISTINCT FROM after_project)) THEN
            PERFORM refproto.index_source(layout, kind, before_source, before_project, NULL);
        ELSIF TG_OP = 'UPDATE' AND kind = 'record'
            AND after_row->>'payload_id' IS NULL AND after_row->>'form_payload_id' IS NULL
            AND octet_length(before_row::text) <= 2000000 AND octet_length(after_row::text) <= 2000000
            AND epic_reference_token_shape(before_row) = epic_reference_token_shape(after_row) THEN
            CONTINUE;
        END IF;
        IF TG_OP <> 'DELETE' THEN
            PERFORM refproto.index_source(layout, kind, after_source, after_project,
                                          epic_reference_document(kind, after_row));
        END IF;
    END LOOP;
    RETURN NULL;
END
$$;

-- Same tables, events, masked columns and order as epic_ref_row; partition
-- clones of the events trigger are created by the parent trigger.
DO $$
DECLARE
    definition text;
BEGIN
    -- Qualify every name in the trigger definitions.
    PERFORM set_config('search_path', 'pg_catalog', true);
    FOR definition IN
        SELECT pg_get_triggerdef(t.oid) FROM pg_trigger t
        WHERE t.tgname = 'epic_ref_row' AND t.tgparentid = 0
    LOOP
        EXECUTE replace(replace(definition, 'TRIGGER epic_ref_row ', 'TRIGGER epic_ref_row_proto '),
                        'checklist.maintain_epic_reference_row(', 'refproto.maintain_row(');
    END LOOP;
END
$$;

-- CL-776 (070251): events keeps epic_ref_row for INSERT and UPDATE only, and the statement
-- trigger epic_ref_gone removes deleted events' rows set-based. The shadow still removes
-- them one row at a time, so the prototypes stay an independent per-row oracle for it.
DO $$
BEGIN
    IF NOT EXISTS (SELECT FROM pg_trigger t WHERE t.tgrelid = 'checklist.events'::regclass
                   AND t.tgname = 'epic_ref_row_proto' AND t.tgtype & 8 <> 0) THEN
        CREATE TRIGGER epic_ref_row_proto_gone AFTER DELETE ON checklist.events
            FOR EACH ROW EXECUTE FUNCTION refproto.maintain_row('event');
    END IF;
END
$$;
