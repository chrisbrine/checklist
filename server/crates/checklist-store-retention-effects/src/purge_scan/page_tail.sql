SELECT p.principal::text, p.command_id::text,
       COALESCE(c.protected, false) AS protected,
       COALESCE(c.scope_match, false) AS scope_match,
       COALESCE(c.matched_keys, ARRAY[]::text[]) AS matched_keys,
       c.payload_id,
       c.payload_bytes::bigint AS bytes,
       (SELECT count(*) FROM page) = $5::bigint AS more
FROM page p
LEFT JOIN checked c ON (c.principal, c.command_id) = (p.principal, p.command_id)
    AND (c.scope_match OR cardinality(c.matched_keys) > 0 OR c.payload_id IS NOT NULL)
WHERE c.command_id IS NOT NULL OR p.place = (SELECT count(*) FROM page)
ORDER BY p.place
