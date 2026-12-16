SELECT EXISTS(
    SELECT FROM checklist.event_ids i
    JOIN checklist.events e ON (e.occurred_at,e.seq)=(i.occurred_at,i.seq)
    WHERE i.id=($2::text COLLATE "C") AND e.project_id=$1
      AND e.entity_id=$3 AND e.kind='project_imported'
)
