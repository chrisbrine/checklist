SELECT c.result::jsonb,c.payload_id
FROM checklist.commands c
WHERE c.project_id=$1 AND c.principal=$2 AND c.command_id=$3::uuid::text
  AND c.method='work_claim' AND c.state='succeeded' AND c.semantic_committed
  AND c.receipt_kind='command' AND c.incarnation=$5
  AND EXISTS (
    SELECT FROM checklist.owner_proofs original
    JOIN checklist.owner_proofs active_proof
      ON active_proof.device_id=original.device_id AND active_proof.device_generation=original.device_generation
     AND active_proof.principal=original.principal AND active_proof.incarnation=original.incarnation
     AND active_proof.project_id=original.project_id
     AND active_proof.proof_kind=original.proof_kind
     AND (
       original.proof_kind <> 'browser_authelia_session'
       OR (
         original.signed_envelope->>'session_binding_sha256' IS NOT NULL
         AND active_proof.signed_envelope->>'session_binding_sha256' = original.signed_envelope->>'session_binding_sha256'
       )
     )
    WHERE original.command_id=$3 AND original.action='work_claim'
      AND original.project_id=c.project_id AND original.principal=c.principal
      AND original.incarnation=c.incarnation AND original.payload_digest=c.digest
      AND active_proof.challenge_id=$4 AND active_proof.action='work_claim_recover'
  )
