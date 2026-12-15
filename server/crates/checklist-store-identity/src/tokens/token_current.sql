SELECT (used_at IS NULL AND revoked_at IS NULL
        AND expires_at > clock_timestamp()
        AND absolute_expires_at > clock_timestamp())
FROM checklist.auth_tokens
WHERE id = $1
