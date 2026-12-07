SELECT revision::bigint FROM checklist.tickets WHERE (project_id,id) =
    (SELECT project_id,ticket_id FROM checklist.objects WHERE id=$1)
AND NOT purged AND NOT trashed
