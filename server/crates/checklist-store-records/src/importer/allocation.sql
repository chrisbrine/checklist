DO $$
DECLARE
    highest bigint;
BEGIN
    SELECT greatest(coalesce(max(source_order), 0), 0) INTO highest
    FROM checklist.move_import_rows WHERE part LIKE 'records/records--%';
    IF highest = 9223372036854775807 THEN
        RAISE EXCEPTION 'source storage order exhausted' USING ERRCODE = '22003';
    END IF;
    EXECUTE format('ALTER SEQUENCE checklist.record_storage_order RESTART WITH %s', highest + 1);
END;
$$;
