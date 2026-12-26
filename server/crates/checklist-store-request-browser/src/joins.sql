FROM checklist.human_requests r
LEFT JOIN checklist.tickets t ON (t.project_id,t.id)=(r.project_id,r.task_id)
LEFT JOIN checklist.sessions s ON s.id=r.requester_session_id
LEFT JOIN checklist.review_requests v ON (v.project_id,v.task_id,v.id,v.manifest_id)=
    (r.project_id,t.id,r.details->>'review_request_id',r.target_manifest_id)
    AND v.gate='human_approval' AND v.state='human_pending' AND v.details->>'human_request_id'=r.id
    AND t.current_manifest_id=v.manifest_id
