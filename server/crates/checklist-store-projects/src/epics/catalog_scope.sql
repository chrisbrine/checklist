WITH scoped AS NOT MATERIALIZED (
    SELECT e.storage_order,jsonb_build_object(
        'id',e.id,'project_id',e.project_id,'key',left(e.key,128),'name',left(e.name,200),
        'revision',e.revision,'archived',e.archived,'kind','epic',
        'ticket_count',progress.total,'completed_count',progress.completed) AS data
    FROM checklist.epics e
    CROSS JOIN LATERAL (
        SELECT count(*) AS total,count(*) FILTER(WHERE s.category IN ('done','completed')) AS completed
        FROM checklist.tickets t
        LEFT JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
        WHERE (t.project_id,t.epic_id)=(e.project_id,e.id) AND NOT t.purged AND NOT t.trashed
    ) progress
    WHERE e.project_id=$1 AND ($2::boolean IS NULL OR e.archived=$2)
       AND ($3::text='' OR strpos(
           casefold(concat_ws(' ',e.key,e.name,e.details->>'brief') COLLATE "pg_unicode_fast"),
           casefold($3::text COLLATE "pg_unicode_fast"))>0)
)
