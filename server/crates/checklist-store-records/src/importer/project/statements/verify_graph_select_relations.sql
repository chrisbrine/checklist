SELECT EXISTS (
   SELECT FROM checklist.relations r JOIN checklist.tickets t ON t.id=r.target_task_id
   WHERE r.state='active' AND t.project_id<>r.project_id AND NOT EXISTS (
       SELECT FROM checklist.tickets own WHERE own.project_id=r.project_id AND own.id=r.target_task_id
   )
)
