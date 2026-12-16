-- One newest-first probe per (project, kind) on events_kind_scope_idx (CL-690). Only
-- that index supplies the -seq order. No writer or import has ever produced
-- `message_delivery_updated`, so the former unindexed `OR kind='message_delivery_updated'`
-- branch is gone. $1 projects.
SELECT COALESCE((SELECT max(e.seq) FROM unnest($1::text[]) AS scope(project_id)
    CROSS JOIN unnest('{message,delivery,session,task,status,attempt}'::text[]) AS family(kind)
    CROSS JOIN LATERAL (SELECT seq FROM checklist.events WHERE project_id=scope.project_id
      AND entity_kind=family.kind AND entity_kind IS NOT NULL ORDER BY -seq LIMIT 1) e),0)
