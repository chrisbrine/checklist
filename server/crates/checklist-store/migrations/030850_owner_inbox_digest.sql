-- Fold ordered row hashes into a fixed-size cursor fingerprint.
CREATE FUNCTION checklist.owner_inbox_digest_step(state bytea, row_digest bytea)
RETURNS bytea LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
SET search_path = pg_catalog AS $$
    SELECT sha256(state || row_digest)
$$;

CREATE AGGREGATE checklist.owner_inbox_digest(bytea) (
    SFUNC = checklist.owner_inbox_digest_step,
    STYPE = bytea,
    INITCOND = '\x'
);
