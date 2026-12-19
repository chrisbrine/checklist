-- CL-712 prototype, shared by every compact layout. The loader replaces
-- @schema@ with the layout schema. Each target string is stored once, byte-exact
-- (entity_id is text COLLATE "C"), and edges name it by a bigint.
CREATE SCHEMA @schema@;
CREATE TABLE @schema@.targets (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    target checklist.entity_id NOT NULL UNIQUE
);

-- The sorted dictionary IDs of distinct tokens, adding the missing ones. Each
-- statement takes a new snapshot under READ COMMITTED, so a token that a
-- concurrent writer committed after the INSERT's snapshot is read by the last
-- SELECT. A token still invisible (REPEATABLE READ) fails with 40001 and the
-- command retries; no edge is ever written without its dictionary row.
CREATE FUNCTION @schema@.target_ids(tokens text[]) RETURNS bigint[]
LANGUAGE plpgsql SET search_path = @schema@, checklist, pg_catalog AS $$
DECLARE
    found bigint[];
BEGIN
    SELECT coalesce(array_agg(t.id ORDER BY t.id), '{}') INTO found
    FROM targets t WHERE t.target = ANY(tokens);
    IF cardinality(found) = cardinality(tokens) THEN
        RETURN found;
    END IF;
    INSERT INTO targets (target)
    SELECT token FROM unnest(tokens) token
    WHERE NOT EXISTS (SELECT FROM targets t WHERE t.target = token)
    ON CONFLICT (target) DO NOTHING;
    SELECT coalesce(array_agg(t.id ORDER BY t.id), '{}') INTO found
    FROM targets t WHERE t.target = ANY(tokens);
    IF cardinality(found) <> cardinality(tokens) THEN
        RAISE EXCEPTION USING ERRCODE = '40001', MESSAGE = 'reference dictionary changed concurrently';
    END IF;
    RETURN found;
END
$$;
