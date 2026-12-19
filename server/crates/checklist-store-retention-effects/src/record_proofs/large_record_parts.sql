-- Row-version fingerprint of each payload's parts (ordinal and xmin), read without the part
-- data. Any rewrite of a part changes it. `read_body` computes the same text while it streams.
SELECT pp.payload_id AS payload,
       sha256(convert_to(string_agg(','||pp.ordinal::text||':'||pp.xmin::text,'' ORDER BY pp.ordinal),
                         'UTF8')) AS fingerprint
FROM checklist.payload_parts pp
WHERE pp.payload_id=ANY($1::uuid[])
GROUP BY pp.payload_id
