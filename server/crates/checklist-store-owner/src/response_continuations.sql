SELECT a.id::text,min(m.id::text) AS message_id
FROM checklist.request_responses a JOIN checklist.messages m
    ON m.project_id=a.project_id AND m.details->>'human_response_id'=a.id
    AND m.details->>'human_request_id'=a.request_id
WHERE a.project_id=$1 AND a.request_id=$2 AND
