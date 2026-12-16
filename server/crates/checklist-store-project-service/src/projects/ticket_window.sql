WITH input AS (
    SELECT $2::jsonb AS q, $3::text AS pattern, $4::text AS locale,
           $5::boolean AS owner_view, $6::boolean AS include_triages
), triages AS MATERIALIZED (
    SELECT g.*
    FROM checklist.triages g, input
    WHERE g.project_id=ANY($1::text[]) AND (owner_view OR q ? 'triage_id')
), surface AS MATERIALIZED (
    SELECT t.project_id,t.id,t.key,t.updated_at,t.created_at,t.sort_order,t.priority,t.storage_order,
        t.readiness,t.archived,t.epic_id,s.category,s.name AS status_name,t.status_id,p.name AS project_name,
        t.title,t.brief,epic.name AS epic_name,m.triage_id,t.assigned_owner,t.assigned_session_id,
        COALESCE(t.details->'planned_assignee'->>'kind',t.details->>'planned_assignee',
          t.details->>'assignee',CASE WHEN t.assigned_owner THEN 'human' WHEN t.assigned_session_id IS NOT NULL THEN 'agent' ELSE 'unassigned' END) AS planned,
        a.session_id AS actual,
        t.archived OR COALESCE(s.category IN ('done','completed','canceled','cancelled'),false) AS closed
    FROM checklist.tickets t JOIN checklist.projects p ON p.id=t.project_id
    LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
    LEFT JOIN checklist.epics epic ON epic.project_id=t.project_id AND epic.id=t.epic_id
    LEFT JOIN checklist.triage_memberships m ON m.project_id=t.project_id AND m.task_id=t.id AND m.exited_at IS NULL
    LEFT JOIN checklist.attempts a ON a.project_id=t.project_id AND a.task_id=t.id AND a.id=t.active_attempt_id AND a.state='active'
    CROSS JOIN input
    WHERE t.project_id=ANY($1::text[]) AND NOT t.purged AND t.trashed=(q->>'surface'='trash')
      AND (q->>'epic_id' IS NULL OR t.epic_id=q->>'epic_id')
      AND (q->>'triage_id' IS NULL OR m.triage_id=q->>'triage_id')
      AND (NOT q ? 'keys' OR EXISTS (SELECT 1 FROM jsonb_array_elements_text(q->'keys') k
        WHERE casefold(t.key COLLATE "pg_unicode_fast")=k))
      AND CASE WHEN NOT owner_view THEN t.archived=(q->>'archived')::boolean
             ELSE q->>'surface'='trash' OR (t.archived OR COALESCE(s.category IN ('done','completed','canceled','cancelled'),false))=(q->>'surface'='archived') END
), facets AS (
    SELECT f.* FROM surface f, input
    WHERE CASE WHEN NOT owner_view THEN
      jsonb_array_length(q->'status_ids')=0 OR (q->'status_ids') ? f.status_id
    ELSE
      (q->>'status_filter'='all' OR (q->>'status_filter'<>'active' AND f.status_id=q->>'status_filter') OR f.category=q->>'status_filter'
        OR (q->>'status_filter'='archived' AND f.archived)
        OR (q->>'status_filter'='done' AND f.category IN ('done','completed'))
        OR (q->>'status_filter'='canceled' AND f.category IN ('canceled','cancelled'))
        OR (q->>'status_filter'='draft' AND f.readiness='draft' AND NOT f.closed)
        OR (q->>'status_filter'='ready' AND f.readiness='ready' AND f.category='queued'))
      AND (q->>'tag_filter'='all' OR EXISTS(SELECT 1 FROM checklist.ticket_tags t
            WHERE t.project_id=f.project_id AND t.ticket_id=f.id AND t.tag_id=q->>'tag_filter'))
      AND CASE WHEN jsonb_array_length(q->'view_tags')=0 THEN true
        WHEN q->>'tag_mode'='all' THEN NOT EXISTS(
          SELECT 1 FROM jsonb_array_elements_text(q->'view_tags') want
          WHERE NOT EXISTS(SELECT 1 FROM checklist.ticket_tags t WHERE t.project_id=f.project_id AND t.ticket_id=f.id AND t.tag_id=want))
        ELSE (q->>'tag_mode'='any')=EXISTS(SELECT 1 FROM checklist.ticket_tags t
            WHERE t.project_id=f.project_id AND t.ticket_id=f.id AND (q->'view_tags') ? t.tag_id) END
      AND (q->>'planned'='all' OR (q->>'planned'='unassigned' AND f.planned IN ('unassigned','none',''))
          OR f.planned=q->>'planned' OR f.assigned_session_id=q->>'planned')
      AND (q->>'actual'='all' OR (q->>'actual'='unassigned' AND actual IS NULL) OR actual=q->>'actual'
          OR (q->>'actual'='agent' AND actual IS NOT NULL AND actual<>'human'))
      AND (q->>'view_epic'='all' OR (q->>'view_epic'='none' AND f.epic_id IS NULL) OR f.epic_id=q->>'view_epic')
      AND (q->>'view_triage'='all' OR (q->>'view_triage'='none' AND f.triage_id IS NULL) OR f.triage_id=q->>'view_triage')
    END
), search_notes AS MATERIALIZED (
    SELECT m.project_id,m.task_id,m.id,m.storage_order,octet_length(m.body)::bigint + 1 AS bytes
    FROM facets f CROSS JOIN input
    JOIN checklist.messages m ON m.project_id=f.project_id AND m.task_id=f.id
    LEFT JOIN checklist.conversations c ON c.project_id=m.project_id AND c.id=m.conversation_id
    WHERE owner_view AND q->>'text'<>'' AND m.triage_id IS NULL AND m.epic_id IS NULL
      AND (m.conversation_id IS NULL OR c.owner_participant)
    LIMIT 10001
), search_budget AS MATERIALIZED (
    SELECT count(*)<=10000 AND COALESCE(sum(bytes),0)<=16*1024*1024 AS fits FROM search_notes
), needle AS MATERIALIZED (
    SELECT q->>'text' AS text, plan.folded, plan.gaps, plan.wide, plan.pieces
    FROM input CROSS JOIN LATERAL checklist.ticket_search_plan(q->>'text', locale) plan
), matching AS MATERIALIZED (
    SELECT f.* FROM facets f CROSS JOIN input CROSS JOIN needle
    LEFT JOIN triages g ON include_triages AND g.project_id=f.project_id AND g.id=f.triage_id
    -- Same notes as search_notes; the index lookup per ticket avoids rescanning a CTE.
    CROSS JOIN LATERAL (SELECT string_agg(m.body,' ' ORDER BY m.storage_order) AS bodies
        FROM search_budget b CROSS JOIN checklist.messages m
        LEFT JOIN checklist.conversations c ON c.project_id=m.project_id AND c.id=m.conversation_id
        WHERE owner_view AND needle.text<>'' AND b.fits AND m.project_id=f.project_id AND m.task_id=f.id
          AND m.triage_id IS NULL AND m.epic_id IS NULL AND (m.conversation_id IS NULL OR c.owner_participant)) n
    WHERE needle.text='' OR CASE WHEN NOT owner_view THEN
        checklist.ticket_matches(COALESCE(f.title,'') || ' ' || COALESCE(f.brief,'') || ' ' || COALESCE(f.key,''),
          folded,pattern,gaps,locale,wide,pieces)
        ELSE checklist.ticket_matches(COALESCE(f.title,'') || ' ' || COALESCE(f.key,'') || ' ' || COALESCE(f.brief,'') ||
          ' ' || f.project_name || COALESCE(' ' || n.bodies,''),folded,pattern,gaps,locale,wide,pieces)
        OR (g.id IS NOT NULL AND (q->>'surface'='archived' OR NOT g.archived) AND
            checklist.ticket_matches(g.key || ' ' || g.name || ' ' || COALESCE(g.details->>'purpose','') || ' ' || f.project_name,
              folded,pattern,gaps,locale,wide,pieces))
        END
), visible AS MATERIALIZED (
    SELECT g.project_id,g.id,g.name
    FROM triages g JOIN checklist.projects p ON p.id=g.project_id CROSS JOIN input CROSS JOIN needle
    WHERE include_triages AND (q->>'surface'='archived' OR NOT g.archived)
      AND EXISTS(SELECT 1 FROM surface f WHERE f.project_id=g.project_id AND f.triage_id=g.id)
      AND (EXISTS(SELECT 1 FROM matching f WHERE f.project_id=g.project_id AND f.triage_id=g.id)
        OR (needle.text<>'' AND checklist.ticket_matches(g.key || ' ' || g.name || ' ' ||
                COALESCE(g.details->>'purpose','') || ' ' || p.name, folded,pattern,gaps,locale,wide,pieces)))
), ordinary_styles AS (
    SELECT f.id,f.project_id,
        CASE WHEN f.readiness='draft' AND f.category='queued' THEN 'draft'
             WHEN f.category IN ('in_progress','working') THEN 'active'
             WHEN f.category='in_review' THEN 'review'
             WHEN f.category='completed' THEN 'done'
             WHEN f.category='cancelled' THEN 'canceled' ELSE f.category END AS display_category
    FROM matching f
), styled AS (
    SELECT f.*, display_category,
        CASE WHEN display_category='draft' AND NOT f.archived THEN 'Drafts'
             WHEN display_category='active' AND NOT f.archived THEN 'Active' ELSE
          CASE WHEN f.archived THEN 'Archived · ' ELSE '' END ||
          CASE WHEN display_category='draft' THEN 'Draft'
           WHEN display_category='done' THEN CASE WHEN lower(COALESCE(f.status_name,'')) IN ('','done','completed') THEN 'Done' ELSE 'Done · '||f.status_name END
           WHEN display_category='canceled' THEN CASE WHEN lower(COALESCE(f.status_name,'')) IN ('','canceled','cancelled') THEN 'Canceled' ELSE 'Canceled · '||f.status_name END
           ELSE COALESCE(f.status_name,f.category,'') END END AS display_label
    FROM matching f JOIN ordinary_styles a USING(project_id,id)
), units AS (
    SELECT f.project_id,f.id,f.key,g.id AS group_id,g.name AS triage_label,f.epic_name,f.archived,
        f.updated_at,f.created_at,f.sort_order,f.priority,f.storage_order,display_category,display_label
    FROM styled f LEFT JOIN visible g ON g.project_id=f.project_id AND g.id=f.triage_id
    UNION ALL
    SELECT project_id,NULL,NULL,id,name,NULL,NULL,NULL,NULL,NULL,NULL,0,NULL,NULL FROM visible
), ranked AS (
    SELECT u.*,
        CASE display_category WHEN 'active' THEN 0 WHEN 'review' THEN 1
          WHEN 'ready' THEN 2 WHEN 'queued' THEN 3 WHEN 'blocked' THEN 4
          WHEN 'parked' THEN 5 WHEN 'draft' THEN 6 WHEN 'done' THEN 7 WHEN 'canceled' THEN 8 ELSE 99 END AS category_rank,
        CASE priority WHEN 'urgent' THEN 0 WHEN 'high' THEN 1 WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END AS priority_rank
    FROM units u
), group_matches AS (
    SELECT project_id,triage_id,count(*) AS matched FROM matching
    WHERE triage_id IS NOT NULL AND $6 GROUP BY project_id,triage_id
), ordered AS (
    SELECT project_id,id,group_id, row_number() OVER (ORDER BY
        (group_id IS NULL), triage_label COLLATE checklist.ticket_label_order, group_id COLLATE "C",
        (id IS NOT NULL),
        CASE WHEN owner_view AND (group_id IS NOT NULL OR q->>'group_by'='status') THEN archived END NULLS FIRST,
        CASE WHEN owner_view AND (group_id IS NOT NULL OR q->>'group_by'='status') THEN category_rank END,
        (CASE WHEN owner_view AND (group_id IS NOT NULL OR q->>'group_by'='status') THEN display_label
            WHEN owner_view AND q->>'group_by'='epic' THEN COALESCE(epic_name,'No Epic') END) COLLATE "C",
        CASE WHEN NOT owner_view THEN storage_order END,
        CASE WHEN owner_view AND q->>'order_by'='updated_desc' THEN updated_at END DESC NULLS LAST,
        CASE WHEN owner_view AND q->>'order_by'='updated_desc' THEN id END DESC,
        CASE WHEN owner_view AND q->>'order_by'='priority' THEN priority_rank END,
        CASE WHEN owner_view AND q->>'order_by'<>'updated_desc' THEN COALESCE(sort_order,1) END,
        CASE WHEN owner_view AND q->>'order_by'<>'updated_desc' THEN created_at END NULLS FIRST,
        CASE WHEN owner_view AND q->>'order_by'<>'updated_desc' THEN key END COLLATE checklist.ticket_label_order,
        id,project_id) AS position
    FROM ranked CROSS JOIN input
)
SELECT (SELECT count(*) FROM surface) AS scoped,(SELECT count(*) FROM matching) AS matched,
       COALESCE((SELECT jsonb_agg(jsonb_build_array(chosen.project_id,chosen.id,chosen.group_id,COALESCE(g.matched,0)) ORDER BY position)
           FROM (SELECT * FROM ordered ORDER BY position OFFSET $7 LIMIT $8) chosen
           LEFT JOIN group_matches g ON g.project_id=chosen.project_id AND g.triage_id=chosen.group_id),'[]'::jsonb) AS window,
       (SELECT fits FROM search_budget) AS search_fits
