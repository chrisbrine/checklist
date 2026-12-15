SELECT floor(extract(epoch FROM (LEAST(expires_at,absolute_expires_at) - clock_timestamp()))*1000)::bigint
FROM checklist.auth_tokens
WHERE id=$1 AND NOT (used_at IS NOT NULL OR revoked_at IS NOT NULL)
