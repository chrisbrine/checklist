SELECT EXISTS (SELECT FROM checklist.events WHERE project_id=$1
AND kind='media_round_deleted' AND entity_id=$2 AND actor=$3
AND payload=$4)
