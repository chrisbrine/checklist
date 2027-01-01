-- Decode detached command payloads once and extract exact matching tokens.
-- A NULL decode (missing, corrupt, invalid UTF-8/JSON, or limit exceeded)
-- returns corrupt=true so the caller fails closed like COALESCE(..., true).
WITH decoded AS MATERIALIZED (
    SELECT c.principal, c.command_id, checklist.retention_receipt_payload(c.payload_id) AS doc
    FROM unnest($1::text[], $2::text[], $3::uuid[]) AS c(principal, command_id, payload_id)
), checked AS MATERIALIZED (
    SELECT d.principal, d.command_id, d.doc IS NULL AS corrupt,
           CASE WHEN d.doc IS NOT NULL AND cardinality($4::text[]) > 0 THEN ARRAY(
               SELECT DISTINCT tok.val
               FROM jsonb_path_query(d.doc, 'strict $.**') AS tree(token)
               CROSS JOIN LATERAL (
                   SELECT key AS val FROM jsonb_object_keys(token) AS key
                    WHERE jsonb_typeof(token) = 'object'
                   UNION ALL
                   SELECT token #>> '{}' WHERE jsonb_typeof(token) = 'string'
               ) tok
               WHERE tok.val COLLATE "C" IN (SELECT unnest($4::text[]))
           ) ELSE ARRAY[]::text[] END AS matched_keys
    FROM decoded d
)
SELECT principal, command_id, corrupt, matched_keys
FROM checked
WHERE corrupt OR cardinality(matched_keys) > 0
