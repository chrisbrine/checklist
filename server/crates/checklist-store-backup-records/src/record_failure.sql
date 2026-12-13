UPDATE checklist.backup_generations g
SET details=(g.details - 'failure_object_id' - 'failure_incarnation')
    || jsonb_build_object('failure_code',$2::text, 'failed_at',clock_timestamp(),
        'failure_incarnation',(SELECT incarnation FROM checklist.installation WHERE singleton))
    || coalesce((
        SELECT jsonb_build_object('failure_object_id',c.object_id)
        FROM checklist.backup_capture_locators c
        JOIN checklist.backup_capture_barriers b ON b.backup_id=c.backup_id
        WHERE (c.backup_id,c.object_id)=(g.id,$3::uuid)
          AND c.dispatch_at IS NOT NULL AND c.released_at IS NOT NULL
          AND b.state='aborted' AND $2='NOT_FOUND'
    ),'{}'::jsonb)
WHERE g.id=$1 AND g.state='incomplete'
