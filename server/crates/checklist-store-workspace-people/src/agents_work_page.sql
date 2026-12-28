-- The authorized projection also captures time-only quiet transitions
-- and computer regrouping, neither of which requires a project event.
SELECT encode(checklist.owner_inbox_digest(
           sha256(convert_to(item::text, 'UTF8')) ORDER BY ordinal
       ), 'hex') AS basis,
       COALESCE(jsonb_agg(item ORDER BY ordinal)
           FILTER (WHERE ordinal > $5::bigint AND ordinal <= $5 + $4::bigint), '[]'::jsonb) AS rows
FROM ranked
