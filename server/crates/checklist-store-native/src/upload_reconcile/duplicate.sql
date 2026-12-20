-- The same bytes are already published for this ticket under another object (CL-784).
SELECT EXISTS (
    SELECT 1 FROM checklist.objects d
    WHERE d.project_id = $1 AND d.ticket_id = $2 AND d.kind = $3 AND d.id <> $4
      AND d.state = 'available' AND d.size = $5 AND d.sha256 = $6
)
