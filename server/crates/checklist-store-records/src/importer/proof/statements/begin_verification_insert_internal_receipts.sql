INSERT INTO checklist.internal_receipts (id,family,revision,details)
VALUES ($1,'move_verification',1,$2)
ON CONFLICT (id) DO UPDATE SET details=EXCLUDED.details
WHERE internal_receipts.family=EXCLUDED.family
