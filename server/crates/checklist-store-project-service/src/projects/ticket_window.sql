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
), search_bodies AS MATERIALIZED (
    SELECT n.project_id,n.task_id,string_agg(m.body,' ' ORDER BY n.storage_order) AS bodies
    FROM search_budget b CROSS JOIN search_notes n
    JOIN checklist.messages m ON m.project_id=n.project_id AND m.id=n.id
    WHERE b.fits GROUP BY n.project_id,n.task_id
), worker_search AS (
    SELECT q->>'text' AS needle, regexp_count(q->>'text',' ') AS gaps,
        split_part(replace(lower(locale),'_','-'),'-',1) NOT IN ('az','tr') AS standard,
        (q->>'text') COLLATE "C" !~ E'[^ -~\t\r\n]' AS plain,
        (q->>'text') COLLATE "C" !~ E'[^ -~\t\r\nÀ-ÖØ-öø-ÿ]' AS latin
    FROM input
), matching AS MATERIALIZED (
    SELECT f.* FROM facets f CROSS JOIN input
    LEFT JOIN triages g ON include_triages AND g.project_id=f.project_id AND g.id=f.triage_id
    LEFT JOIN search_bodies n ON n.project_id=f.project_id AND n.task_id=f.id
    CROSS JOIN worker_search
    CROSS JOIN LATERAL (SELECT COALESCE(f.title,'') || ' ' || COALESCE(f.brief,'') ||
        ' ' || COALESCE(f.key,'') AS worker_text) w
    WHERE needle='' OR CASE WHEN NOT owner_view THEN CASE
        -- Default ICU differs only by case on this ASCII subset.
        WHEN standard AND plain AND worker_text COLLATE "C" !~ E'[^ -~\t\r\n]' THEN
            strpos(lower(worker_text COLLATE "C"),lower(needle COLLATE "C"))>0
        -- ICU LIKE with leading % tries longer substrings at each offset.
        -- A literal Latin phrase can cross at most its own number of ASCII
        -- spaces. Keep empty parts and overlap by that many words so even
        -- matches across fields and repeated spaces have a complete window.
        WHEN standard AND latin AND gaps <= 8 THEN EXISTS (
            SELECT FROM (
                SELECT string_agg(part,' ') OVER (ORDER BY ord
                    ROWS BETWEEN CURRENT ROW AND gaps FOLLOWING) AS fragment
                FROM string_to_table(worker_text,' ') WITH ORDINALITY AS words(part,ord)
            ) fragments WHERE fragment COLLATE checklist.ticket_search_default LIKE pattern)
        ELSE checklist.ticket_contains(worker_text, pattern, locale) END
        ELSE checklist.ticket_contains(COALESCE(f.title,'') || ' ' || COALESCE(f.key,'') || ' ' || COALESCE(f.brief,'') ||
          ' ' || f.project_name || COALESCE(' ' || n.bodies,''),pattern,locale)
        OR (g.id IS NOT NULL AND (q->>'surface'='archived' OR NOT g.archived) AND
            checklist.ticket_contains(g.key || ' ' || g.name || ' ' || COALESCE(g.details->>'purpose','') || ' ' || f.project_name, pattern,locale))
        END
), visible AS MATERIALIZED (
    SELECT g.project_id,g.id,g.name
    FROM triages g JOIN checklist.projects p ON p.id=g.project_id CROSS JOIN input
    WHERE include_triages AND (q->>'surface'='archived' OR NOT g.archived)
      AND EXISTS(SELECT 1 FROM surface f WHERE f.project_id=g.project_id AND f.triage_id=g.id)
      AND (EXISTS(SELECT 1 FROM matching f WHERE f.project_id=g.project_id AND f.triage_id=g.id)
        OR (q->>'text'<>'' AND checklist.ticket_contains(g.key || ' ' || g.name || ' ' ||
                COALESCE(g.details->>'purpose','') || ' ' || p.name, pattern,locale)))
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
