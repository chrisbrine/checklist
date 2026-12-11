SELECT EXISTS (SELECT 1 FROM checklist.transfer_admissions a
JOIN checklist.transfer_grants g ON g.id=a.grant_id
WHERE g.hold_id=$1 AND a.finished_at IS NULL AND a.deadline>clock_timestamp())
OR EXISTS (SELECT FROM checklist.identity_browser_read_holds b
WHERE b.hold_id=$1 AND b.delivery_ended_at IS NULL AND b.delivery_deadline>clock_timestamp())
