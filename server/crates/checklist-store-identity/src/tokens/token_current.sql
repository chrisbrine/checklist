SELECT (used_at IS NULL AND revoked_at IS NULL
        AND expires_at > clock_timestamp()
        AND absolute_expires_at > clock_timestamp()),
       floor(extract(epoch FROM (LEAST(expires_at, absolute_expires_at) - clock_timestamp())) * 1000)::bigint
FROM checklist.auth_tokens
WHERE id = $1
