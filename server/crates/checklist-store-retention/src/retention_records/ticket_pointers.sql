-- Ignore only the same membership, version and attachment pointers that
-- the ticket removes or checks separately. Classifying a file for accounting
-- must never make a real ownership edge invisible.
SELECT checklist.epic_reference_source_id(family,'record',doc)::text,
       family IN ('objects','object_references','attachments') AS file, ignored
FROM (
    SELECT 'tickets' AS family,to_jsonb(t) AS doc,true AS ignored
    FROM checklist.tickets t WHERE project_id=$1 AND id=$2
    UNION ALL SELECT 'ticket_tags',to_jsonb(t),true FROM checklist.ticket_tags t WHERE project_id=$1 AND ticket_id=$2
    UNION ALL SELECT 'triage_memberships',to_jsonb(t),true FROM checklist.triage_memberships t WHERE project_id=$1 AND task_id=$2
    UNION ALL SELECT 'batch_members',to_jsonb(t),true FROM checklist.batch_members t WHERE project_id=$1 AND task_id=$2
    UNION ALL SELECT 'objects',jsonb_build_object('id',o.id),true FROM checklist.objects o WHERE project_id=$1 AND ticket_id=$2
    UNION ALL SELECT 'attachments',jsonb_build_object('id',a.id),false FROM checklist.attachments a WHERE project_id=$1 AND task_id=$2
    UNION ALL SELECT 'object_references',to_jsonb(r),
        NOT r.active OR (r.ref_kind='attachment' AND EXISTS (
            SELECT FROM checklist.objects own WHERE own.id=r.object_id
              AND own.project_id=$1 AND own.ticket_id=$2 AND own.bucket_role='managed'))
    FROM checklist.object_references r WHERE project_id=$1 AND ticket_id=$2
) pointers
