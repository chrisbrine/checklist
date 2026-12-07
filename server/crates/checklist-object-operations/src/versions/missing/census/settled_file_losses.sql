SELECT id::text FROM checklist.internal_receipts
WHERE id=ANY($1::text[]) AND project_id=$2 AND family='managed_file_loss'
  AND state='settled' AND details->'loss' IS NOT NULL
