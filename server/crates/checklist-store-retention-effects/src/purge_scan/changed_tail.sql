SELECT ch.principal::text, ch.command_id::text,
       c.command_id IS NOT NULL AS terminal,
       COALESCE(c.protected, false) AS protected,
       COALESCE(c.scope_match, false) AS scope_match,
       COALESCE(c.matched_keys, ARRAY[]::text[]) AS matched_keys,
       c.payload_id,
       c.payload_bytes::bigint AS bytes
FROM changed ch
LEFT JOIN checked c ON (c.principal, c.command_id) = (ch.principal, ch.command_id)
