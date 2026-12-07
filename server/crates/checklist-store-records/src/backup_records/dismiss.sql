UPDATE checklist.backup_generations SET revision=revision+1,
   details=details || jsonb_build_object('attention_dismissed_at',clock_timestamp(),
                                       'attention_owner_proof_id',$2::uuid)
WHERE id=$1 AND id=(
   SELECT id FROM checklist.backup_generations
   WHERE (state='incomplete' AND details->>'failure_code'='NOT_FOUND')
      OR (state='complete' AND verified_at IS NOT NULL)
   ORDER BY created_at DESC,id DESC LIMIT 1
) AND state='incomplete' AND NOT (details ? 'attention_dismissed_at')
