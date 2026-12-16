    JOIN checklist.issuer_bindings issuer ON issuer.id=s.id AND issuer.kind='agent_session'
        AND issuer.generation=s.authorization_generation AND issuer.revoked_at IS NULL
    LEFT JOIN checklist.roster_session_roles sr ON sr.session_id=s.id
    LEFT JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
    LEFT JOIN checklist.identity_machines machine ON machine.issuer_id=s.machine_id AND b.session_id IS NOT NULL
    LEFT JOIN checklist.issuer_bindings m ON m.id=machine.issuer_id AND m.kind='machine'
        AND m.revoked_at IS NULL AND m.id<>'unknown'
    LEFT JOIN checklist.roster_physical_hosts h ON h.computer_id=machine.physical_host_id AND m.id IS NOT NULL
    -- An old attestor can anchor a stable label across key rotation. Its
    -- provider and approved workspace do not identify the physical host.
    LEFT JOIN LATERAL (
        SELECT encode(sha256(convert_to('checklist:roster:attested-computer:v1','UTF8') || k.fingerprint),'hex') AS id
        FROM checklist.issuer_keys k
        WHERE k.issuer_id=m.id AND k.purpose='machine_attestation' AND h.computer_id IS NULL
        ORDER BY k.generation LIMIT 1
    ) inferred ON true
