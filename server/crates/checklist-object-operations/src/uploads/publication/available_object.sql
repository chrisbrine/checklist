UPDATE checklist.objects o SET state='available',revision=revision+1,updated_at=clock_timestamp(),
retain_until=(SELECT t.closed_at+make_interval(days=>p.closed_days)
    FROM checklist.tickets t JOIN checklist.projects p ON p.id=t.project_id
    WHERE t.project_id=o.project_id AND t.id=o.ticket_id)
WHERE id=$1 AND state='verifying'
