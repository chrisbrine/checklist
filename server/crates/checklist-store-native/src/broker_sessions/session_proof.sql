SELECT checklist.native_proof_level(s.conversation_proof_location,b.attestation->>'binding_scope'),
       COALESCE(s.conversation_proof_location->>'binding',
           CASE WHEN s.conversation_proof_location->>'proof_level'='app_level'
                AND b.attestation->>'binding_scope'='claude_desktop' THEN 'exclusive_stdio' END)
FROM unnest($1::text[]) WITH ORDINALITY input(id,idx)
JOIN checklist.sessions s ON s.id=input.id
LEFT JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
ORDER BY input.idx
