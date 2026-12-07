SELECT r.id::text,min(m.id::text) AS message_id
FROM checklist.request_responses r JOIN checklist.messages m
    ON m.project_id=r.project_id AND m.details->>'human_response_id'=r.id
    AND m.details->>'human_request_id'=r.request_id
WHERE r.project_id=$1 AND m.task_id=$2 AND r.request_id=$3
    AND m.conversation_id IS NULL AND m.kind='note'
    AND m.details->>'form_revision'=r.form_revision::text
    AND (
        (r.origin='owner_verified' AND m.origin='owner_verified' AND m.owner_proof_id=r.proof_id
            AND m.details->>'protected_notice'='human_request_answer')
        OR (r.origin='legacy_human' AND m.origin='legacy_human' AND m.author_kind='owner')
    )
GROUP BY r.id HAVING count(*)=1
