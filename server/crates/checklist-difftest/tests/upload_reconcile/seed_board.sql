-- One status and Epic for the reconcile fixture's tickets.
WITH status AS (
    INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
    VALUES ($1,'reconcile-ready',1,'Ready','queued',1)
)
INSERT INTO checklist.epics(project_id,id,key,revision,name)
VALUES ($1,'reconcile-epic','UR-E1',1,'Upload reconcile')
