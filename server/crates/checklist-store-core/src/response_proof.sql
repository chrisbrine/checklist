    m.conversation_id IS NULL AND m.kind='note'
    AND m.details->>'form_revision'=a.form_revision::text
    AND (
        (a.origin='owner_verified' AND m.origin='owner_verified' AND m.owner_proof_id=a.proof_id
            AND m.details->>'protected_notice'='human_request_answer')
        OR (a.origin='legacy_human' AND m.origin='legacy_human' AND m.author_kind='owner')
    )
