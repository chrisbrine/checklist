SELECT (details->>'run_id')::uuid,details->>'verifier_build'
FROM checklist.internal_receipts WHERE id=$1 AND family='move_verification'
  AND details ? 'verifier_build' FOR UPDATE
