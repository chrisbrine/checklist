-- Which of the answers ($1,$2) with the payloads $3 name one of the keys $4. $5 is a text pattern
-- that every document naming a key matches, or NULL to read every document. It spares most large
-- documents the checksum and the JSON walk. `encode` keeps printable ASCII and never fails, so a
-- damaged body reaches the same verdict as before: it names nothing.
SELECT c.principal,c.command_id
FROM unnest($1::text[],$2::text[],$3::uuid[]) AS c(principal,command_id,payload_id)
CROSS JOIN LATERAL (
    SELECT string_agg(part.data,''::bytea ORDER BY part.ordinal) AS raw
    FROM checklist.payload_parts part WHERE part.payload_id=c.payload_id
) body
WHERE CASE WHEN $5::text IS NULL OR encode(body.raw,'escape') ~ $5::text
    THEN COALESCE(checklist.retention_references(
        checklist.retention_receipt_payload(c.payload_id),$4::text[]),false)
    ELSE false END
