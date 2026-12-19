-- CL-712 prototype: shared structural keys. A source's JSON object keys (its
-- column names plus nested keys) are stored once per distinct key set, and the
-- source row names that set. The loader replaces @schema@ with the layout.
CREATE TABLE @schema@.shapes (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    digest bytea NOT NULL UNIQUE,
    keys bigint[] NOT NULL
);
CREATE TABLE @schema@.shape_keys (
    shape bigint NOT NULL,
    target bigint NOT NULL,
    PRIMARY KEY (shape, target)
);
CREATE INDEX ON @schema@.shape_keys (target, shape);

-- The shape of sorted, distinct key IDs, adding it when new; NULL for no keys.
-- The digest finds the row and the stored keys confirm it exactly.
CREATE FUNCTION @schema@.shape_id(key_ids bigint[]) RETURNS bigint
LANGUAGE plpgsql SET search_path = @schema@, checklist, pg_catalog AS $$
DECLARE
    sum bytea := sha256(convert_to(array_to_string(key_ids, ','), 'UTF8'));
    found bigint;
BEGIN
    IF cardinality(key_ids) = 0 THEN
        RETURN NULL;
    END IF;
    SELECT s.id INTO found FROM shapes s WHERE s.digest = sum AND s.keys = key_ids;
    IF found IS NULL THEN
        INSERT INTO shapes (digest, keys) VALUES (sum, key_ids)
        ON CONFLICT (digest) DO NOTHING RETURNING id INTO found;
        IF found IS NOT NULL THEN
            INSERT INTO shape_keys (shape, target) SELECT found, unnest(key_ids);
        ELSE
            SELECT s.id INTO found FROM shapes s WHERE s.digest = sum AND s.keys = key_ids;
        END IF;
    END IF;
    IF found IS NULL THEN
        RAISE EXCEPTION USING ERRCODE = '40001', MESSAGE = 'reference shapes changed concurrently';
    END IF;
    RETURN found;
END
$$;
