-- Keyset-paged ticket window for filtered, sorted, search, and non-default views (CL-695).
-- Eliminates OFFSET/WindowAgg, eliminates O(N^2) ordinary_styles self-join, avoids
-- CROSS JOIN input cardinality collapse, and aggregates search notes in a single pass.
-- $1 projects, $2 query jsonb, $3 pattern, $4 locale, $5 owner_view, $6 include_triages,
-- $7 cursor jsonb (nullable), $8 backward bool, $9 limit.
WITH triages AS MATERIALIZED (
    SELECT g.*
    FROM checklist.triages g
    WHERE g.project_id = ANY($1::text[]) AND ($5::boolean OR ($2::jsonb ? 'triage_id'))
), surface AS MATERIALIZED (
    SELECT t.project_id, t.id, t.key, t.updated_at, t.created_at, t.sort_order, t.priority, t.storage_order,
        t.readiness, t.archived, t.epic_id, s.category, s.name AS status_name, t.status_id, p.name AS project_name,
        t.title, t.brief, epic.name AS epic_name, m.triage_id, t.assigned_owner, t.assigned_session_id,
        COALESCE(t.details->'planned_assignee'->>'kind', t.details->>'planned_assignee',
          t.details->>'assignee', CASE WHEN t.assigned_owner THEN 'human' WHEN t.assigned_session_id IS NOT NULL THEN 'agent' ELSE 'unassigned' END) AS planned,
        a.session_id AS actual,
        t.archived OR COALESCE(s.category IN ('done','completed','canceled','cancelled'), false) AS closed
    FROM checklist.tickets t
    JOIN checklist.projects p ON p.id = t.project_id
    LEFT JOIN checklist.statuses s ON s.project_id = t.project_id AND s.id = t.status_id
    LEFT JOIN checklist.epics epic ON epic.project_id = t.project_id AND epic.id = t.epic_id
    LEFT JOIN checklist.triage_memberships m ON m.project_id = t.project_id AND m.task_id = t.id AND m.exited_at IS NULL
    LEFT JOIN checklist.attempts a ON a.project_id = t.project_id AND a.id = t.active_attempt_id AND a.task_id = t.id AND a.state = 'active'
    WHERE t.project_id = ANY($1::text[]) AND NOT t.purged AND t.trashed = (($2::jsonb)->>'surface' = 'trash')
      AND (($2::jsonb)->>'epic_id' IS NULL OR t.epic_id = ($2::jsonb)->>'epic_id')
      AND (($2::jsonb)->>'triage_id' IS NULL OR m.triage_id = ($2::jsonb)->>'triage_id')
      AND (NOT (($2::jsonb) ? 'keys') OR EXISTS (
          SELECT 1 FROM jsonb_array_elements_text(($2::jsonb)->'keys') k
          WHERE casefold(t.key COLLATE "pg_unicode_fast") = k))
      AND CASE WHEN NOT $5::boolean THEN t.archived = (($2::jsonb)->>'archived')::boolean
               ELSE ($2::jsonb)->>'surface' = 'trash'
                 OR (t.archived OR COALESCE(s.category IN ('done','completed','canceled','cancelled'), false)) = (($2::jsonb)->>'surface' = 'archived') END
), facets AS (
    SELECT f.* FROM surface f
    WHERE CASE WHEN NOT $5::boolean THEN
      jsonb_array_length(($2::jsonb)->'status_ids') = 0 OR (($2::jsonb)->'status_ids') ? f.status_id
    ELSE
      (($2::jsonb)->>'status_filter' = 'all'
        OR (($2::jsonb)->>'status_filter' <> 'active' AND f.status_id = ($2::jsonb)->>'status_filter')
        OR f.category = ($2::jsonb)->>'status_filter'
        OR (($2::jsonb)->>'status_filter' = 'archived' AND f.archived)
        OR (($2::jsonb)->>'status_filter' = 'done' AND f.category IN ('done','completed'))
        OR (($2::jsonb)->>'status_filter' = 'canceled' AND f.category IN ('canceled','cancelled'))
        OR (($2::jsonb)->>'status_filter' = 'draft' AND f.readiness = 'draft' AND NOT f.closed)
        OR (($2::jsonb)->>'status_filter' = 'ready' AND f.readiness = 'ready' AND f.category = 'queued'))
      AND (($2::jsonb)->>'tag_filter' = 'all' OR EXISTS (
          SELECT 1 FROM checklist.ticket_tags tt
          WHERE tt.project_id = f.project_id AND tt.ticket_id = f.id AND tt.tag_id = ($2::jsonb)->>'tag_filter'))
      AND CASE WHEN jsonb_array_length(($2::jsonb)->'view_tags') = 0 THEN true
        WHEN ($2::jsonb)->>'tag_mode' = 'all' THEN NOT EXISTS (
          SELECT 1 FROM jsonb_array_elements_text(($2::jsonb)->'view_tags') want
          WHERE NOT EXISTS (SELECT 1 FROM checklist.ticket_tags tt WHERE tt.project_id = f.project_id AND tt.ticket_id = f.id AND tt.tag_id = want))
        ELSE (($2::jsonb)->>'tag_mode' = 'any') = EXISTS (
          SELECT 1 FROM checklist.ticket_tags tt
          WHERE tt.project_id = f.project_id AND tt.ticket_id = f.id AND (($2::jsonb)->'view_tags') ? tt.tag_id) END
      AND (($2::jsonb)->>'planned' = 'all' OR (($2::jsonb)->>'planned' = 'unassigned' AND f.planned IN ('unassigned','none',''))
          OR f.planned = ($2::jsonb)->>'planned' OR f.assigned_session_id = ($2::jsonb)->>'planned')
      AND (($2::jsonb)->>'actual' = 'all' OR (($2::jsonb)->>'actual' = 'unassigned' AND f.actual IS NULL) OR f.actual = ($2::jsonb)->>'actual'
          OR (($2::jsonb)->>'actual' = 'agent' AND f.actual IS NOT NULL AND f.actual <> 'human'))
      AND (($2::jsonb)->>'view_epic' = 'all' OR (($2::jsonb)->>'view_epic' = 'none' AND f.epic_id IS NULL) OR f.epic_id = ($2::jsonb)->>'view_epic')
      AND (($2::jsonb)->>'view_triage' = 'all' OR (($2::jsonb)->>'view_triage' = 'none' AND f.triage_id IS NULL) OR f.triage_id = ($2::jsonb)->>'view_triage')
    END
), search_notes AS MATERIALIZED (
    SELECT m.project_id, m.task_id, m.storage_order, m.body, octet_length(m.body)::bigint + 1 AS bytes
    FROM facets f
    JOIN checklist.messages m ON m.project_id = f.project_id AND m.task_id = f.id
    LEFT JOIN checklist.conversations c ON c.project_id = m.project_id AND c.id = m.conversation_id
    WHERE $5::boolean AND (($2::jsonb)->>'text') <> '' AND m.triage_id IS NULL AND m.epic_id IS NULL
      AND (m.conversation_id IS NULL OR c.owner_participant)
    LIMIT 10001
), search_budget AS MATERIALIZED (
    SELECT count(*) <= 10000 AND COALESCE(sum(bytes), 0) <= 16 * 1024 * 1024 AS fits FROM search_notes
), note_bodies AS MATERIALIZED (
    SELECT sn.project_id, sn.task_id, string_agg(sn.body, ' ' ORDER BY sn.storage_order) AS bodies
    FROM search_notes sn, search_budget b
    WHERE b.fits
    GROUP BY sn.project_id, sn.task_id
), needle AS MATERIALIZED (
    SELECT (($2::jsonb)->>'text') AS text, plan.folded, plan.gaps, plan.wide, plan.pieces
    FROM checklist.ticket_search_plan(($2::jsonb)->>'text', $4::text) plan
), matching AS MATERIALIZED (
    SELECT f.*,
        checklist.ticket_counter_category(f.readiness, f.category) AS display_category
    FROM facets f
    CROSS JOIN needle
    LEFT JOIN triages g ON $6::boolean AND g.project_id = f.project_id AND g.id = f.triage_id
    LEFT JOIN note_bodies nb ON $5::boolean AND needle.text <> '' AND nb.project_id = f.project_id AND nb.task_id = f.id
    WHERE needle.text = '' OR CASE WHEN NOT $5::boolean THEN
        checklist.ticket_matches(COALESCE(f.title,'') || ' ' || COALESCE(f.brief,'') || ' ' || COALESCE(f.key,''),
          needle.folded, $3::text, needle.gaps, $4::text, needle.wide, needle.pieces)
        ELSE checklist.ticket_matches(COALESCE(f.title,'') || ' ' || COALESCE(f.key,'') || ' ' || COALESCE(f.brief,'') ||
          ' ' || f.project_name || COALESCE(' ' || nb.bodies, ''), needle.folded, $3::text, needle.gaps, $4::text, needle.wide, needle.pieces)
        OR (g.id IS NOT NULL AND (($2::jsonb)->>'surface' = 'archived' OR NOT g.archived) AND
            checklist.ticket_matches(g.key || ' ' || g.name || ' ' || COALESCE(g.details->>'purpose','') || ' ' || f.project_name,
              needle.folded, $3::text, needle.gaps, $4::text, needle.wide, needle.pieces))
        END
), visible AS MATERIALIZED (
    SELECT g.project_id, g.id, g.name
    FROM triages g
    JOIN checklist.projects p ON p.id = g.project_id
    CROSS JOIN needle
    WHERE $6::boolean AND (($2::jsonb)->>'surface' = 'archived' OR NOT g.archived)
      AND EXISTS (SELECT 1 FROM surface f WHERE f.project_id = g.project_id AND f.triage_id = g.id)
      AND (EXISTS (SELECT 1 FROM matching f WHERE f.project_id = g.project_id AND f.triage_id = g.id)
        OR (needle.text <> '' AND checklist.ticket_matches(g.key || ' ' || g.name || ' ' ||
                COALESCE(g.details->>'purpose','') || ' ' || p.name, needle.folded, $3::text, needle.gaps, $4::text, needle.wide, needle.pieces)))
), styled AS (
    SELECT f.*,
        CASE WHEN f.display_category = 'draft' AND NOT f.archived THEN 'Drafts'
             WHEN f.display_category = 'active' AND NOT f.archived THEN 'Active' ELSE
          CASE WHEN f.archived THEN 'Archived · ' ELSE '' END ||
          CASE WHEN f.display_category = 'draft' THEN 'Draft'
           WHEN f.display_category = 'done' THEN CASE WHEN lower(COALESCE(f.status_name,'')) IN ('','done','completed') THEN 'Done' ELSE 'Done · ' || f.status_name END
           WHEN f.display_category = 'canceled' THEN CASE WHEN lower(COALESCE(f.status_name,'')) IN ('','canceled','cancelled') THEN 'Canceled' ELSE 'Canceled · ' || f.status_name END
           ELSE COALESCE(f.status_name, f.category, '') END END AS display_label
    FROM matching f
), units AS (
    SELECT f.project_id, f.id, f.key, g.id AS group_id, g.name AS triage_label, f.epic_name, f.archived,
        f.updated_at, f.created_at, f.sort_order, f.priority, f.storage_order, f.display_category, f.display_label
    FROM styled f LEFT JOIN visible g ON g.project_id = f.project_id AND g.id = f.triage_id
    UNION ALL
    SELECT project_id, NULL, NULL, id, name, NULL, NULL, NULL, NULL, NULL, NULL, 0, NULL, NULL FROM visible
), keyed AS (
    SELECT u.project_id::text, u.id::text, u.group_id::text,
        (CASE WHEN u.group_id IS NULL THEN 1 ELSE 0 END)::smallint AS kind_rank,
        COALESCE(u.triage_label, '') AS k_triage_label,
        COALESCE(u.group_id::text, '') AS k_group_id,
        (CASE WHEN u.id IS NULL THEN 0 ELSE 1 END)::smallint AS row_rank,
        CASE WHEN $5::boolean AND (u.group_id IS NOT NULL OR ($2::jsonb)->>'group_by' = 'status') THEN COALESCE(u.archived, false) ELSE false END AS k_archived,
        (CASE WHEN $5::boolean AND (u.group_id IS NOT NULL OR ($2::jsonb)->>'group_by' = 'status') THEN
            CASE u.display_category WHEN 'active' THEN 0 WHEN 'review' THEN 1
              WHEN 'ready' THEN 2 WHEN 'queued' THEN 3 WHEN 'blocked' THEN 4
              WHEN 'parked' THEN 5 WHEN 'draft' THEN 6 WHEN 'done' THEN 7 WHEN 'canceled' THEN 8 ELSE 99 END
            ELSE 0 END)::smallint AS k_category_rank,
        CASE WHEN $5::boolean AND (u.group_id IS NOT NULL OR ($2::jsonb)->>'group_by' = 'status') THEN COALESCE(u.display_label, '')
             WHEN $5::boolean AND ($2::jsonb)->>'group_by' = 'epic' THEN COALESCE(u.epic_name, 'No Epic')
             ELSE '' END AS k_group_label,
        CASE WHEN NOT $5::boolean THEN u.storage_order ELSE 0::bigint END AS k_storage_order,
        CASE WHEN $5::boolean AND ($2::jsonb)->>'order_by' = 'updated_desc' THEN u.updated_at END AS k_updated_at,
        (CASE WHEN $5::boolean AND ($2::jsonb)->>'order_by' = 'priority' THEN
            CASE COALESCE(u.priority, 'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1 WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END
            ELSE 0 END)::smallint AS k_priority_rank,
        CASE WHEN $5::boolean AND ($2::jsonb)->>'order_by' <> 'updated_desc' THEN COALESCE(u.sort_order, 1) ELSE 0::bigint END AS k_sort_order,
        CASE WHEN $5::boolean AND ($2::jsonb)->>'order_by' <> 'updated_desc' THEN u.created_at END AS k_created_at,
        CASE WHEN $5::boolean AND ($2::jsonb)->>'order_by' <> 'updated_desc' THEN COALESCE(u.key, '') ELSE '' END AS k_key,
        COALESCE(u.id::text, '') AS k_id
    FROM units u
), cmp_rows AS (
    SELECT k.*,
        CASE WHEN $7::jsonb IS NULL THEN 0
        ELSE (
          CASE
            WHEN (k.kind_rank, k.k_triage_label COLLATE checklist.ticket_label_order, k.k_group_id COLLATE "C",
                  k.row_rank, k.k_archived, k.k_category_rank, k.k_group_label COLLATE "C", k.k_storage_order)
               < (($7::jsonb->>'kind_rank')::smallint, ($7::jsonb->>'triage_label') COLLATE checklist.ticket_label_order,
                  ($7::jsonb->>'group_id') COLLATE "C", ($7::jsonb->>'row_rank')::smallint,
                  ($7::jsonb->>'archived')::boolean, ($7::jsonb->>'category_rank')::smallint,
                  ($7::jsonb->>'group_label') COLLATE "C", ($7::jsonb->>'storage_order')::bigint) THEN -1
            WHEN (k.kind_rank, k.k_triage_label COLLATE checklist.ticket_label_order, k.k_group_id COLLATE "C",
                  k.row_rank, k.k_archived, k.k_category_rank, k.k_group_label COLLATE "C", k.k_storage_order)
               > (($7::jsonb->>'kind_rank')::smallint, ($7::jsonb->>'triage_label') COLLATE checklist.ticket_label_order,
                  ($7::jsonb->>'group_id') COLLATE "C", ($7::jsonb->>'row_rank')::smallint,
                  ($7::jsonb->>'archived')::boolean, ($7::jsonb->>'category_rank')::smallint,
                  ($7::jsonb->>'group_label') COLLATE "C", ($7::jsonb->>'storage_order')::bigint) THEN 1
            WHEN $5::boolean AND ($2::jsonb)->>'order_by' = 'updated_desc' THEN
              CASE
                WHEN (COALESCE(k.k_updated_at, '-infinity'::timestamptz), k.k_id COLLATE "C")
                   > (COALESCE(($7::jsonb->>'updated_at')::timestamptz, '-infinity'::timestamptz), ($7::jsonb->>'id') COLLATE "C") THEN -1
                WHEN (COALESCE(k.k_updated_at, '-infinity'::timestamptz), k.k_id COLLATE "C")
                   < (COALESCE(($7::jsonb->>'updated_at')::timestamptz, '-infinity'::timestamptz), ($7::jsonb->>'id') COLLATE "C") THEN 1
                WHEN k.project_id COLLATE "C" < ($7::jsonb->>'project_id') COLLATE "C" THEN -1
                WHEN k.project_id COLLATE "C" > ($7::jsonb->>'project_id') COLLATE "C" THEN 1
                ELSE 0 END
            ELSE
              CASE
                WHEN (k.k_priority_rank, k.k_sort_order, COALESCE(k.k_created_at, '-infinity'::timestamptz),
                      k.k_key COLLATE checklist.ticket_label_order, k.k_id COLLATE "C", k.project_id COLLATE "C")
                   < (($7::jsonb->>'priority_rank')::smallint, ($7::jsonb->>'sort_order')::bigint,
                      COALESCE(($7::jsonb->>'created_at')::timestamptz, '-infinity'::timestamptz),
                      ($7::jsonb->>'ticket_key') COLLATE checklist.ticket_label_order,
                      ($7::jsonb->>'id') COLLATE "C", ($7::jsonb->>'project_id') COLLATE "C") THEN -1
                WHEN (k.k_priority_rank, k.k_sort_order, COALESCE(k.k_created_at, '-infinity'::timestamptz),
                      k.k_key COLLATE checklist.ticket_label_order, k.k_id COLLATE "C", k.project_id COLLATE "C")
                   > (($7::jsonb->>'priority_rank')::smallint, ($7::jsonb->>'sort_order')::bigint,
                      COALESCE(($7::jsonb->>'created_at')::timestamptz, '-infinity'::timestamptz),
                      ($7::jsonb->>'ticket_key') COLLATE checklist.ticket_label_order,
                      ($7::jsonb->>'id') COLLATE "C", ($7::jsonb->>'project_id') COLLATE "C") THEN 1
                ELSE 0 END
          END
        ) END AS rel
    FROM keyed k
), group_matches AS (
    SELECT project_id, triage_id, count(*)::bigint AS matched FROM matching
    WHERE triage_id IS NOT NULL AND $6::boolean GROUP BY project_id, triage_id
), chosen AS (
    SELECT c.*
    FROM cmp_rows c
    WHERE $7::jsonb IS NULL OR (CASE WHEN $8::boolean THEN c.rel < 0 ELSE c.rel > 0 END)
    ORDER BY
        CASE WHEN NOT $8::boolean THEN c.kind_rank ELSE -c.kind_rank END ASC,
        CASE WHEN NOT $8::boolean THEN c.k_triage_label END COLLATE checklist.ticket_label_order ASC,
        CASE WHEN $8::boolean THEN c.k_triage_label END COLLATE checklist.ticket_label_order DESC,
        CASE WHEN NOT $8::boolean THEN c.k_group_id END COLLATE "C" ASC,
        CASE WHEN $8::boolean THEN c.k_group_id END COLLATE "C" DESC,
        CASE WHEN NOT $8::boolean THEN c.row_rank ELSE -c.row_rank END ASC,
        CASE WHEN NOT $8::boolean THEN c.k_archived END ASC,
        CASE WHEN $8::boolean THEN c.k_archived END DESC,
        CASE WHEN NOT $8::boolean THEN c.k_category_rank ELSE -c.k_category_rank END ASC,
        CASE WHEN NOT $8::boolean THEN c.k_group_label END COLLATE "C" ASC,
        CASE WHEN $8::boolean THEN c.k_group_label END COLLATE "C" DESC,
        CASE WHEN NOT $8::boolean THEN c.k_storage_order END ASC,
        CASE WHEN $8::boolean THEN c.k_storage_order END DESC,
        CASE WHEN NOT $8::boolean THEN c.k_updated_at END DESC NULLS LAST,
        CASE WHEN $8::boolean THEN c.k_updated_at END ASC NULLS FIRST,
        CASE WHEN NOT $8::boolean AND $5::boolean AND ($2::jsonb)->>'order_by' = 'updated_desc' THEN c.k_id END COLLATE "C" DESC,
        CASE WHEN $8::boolean AND $5::boolean AND ($2::jsonb)->>'order_by' = 'updated_desc' THEN c.k_id END COLLATE "C" ASC,
        CASE WHEN NOT $8::boolean THEN c.k_priority_rank ELSE -c.k_priority_rank END ASC,
        CASE WHEN NOT $8::boolean THEN c.k_sort_order END ASC,
        CASE WHEN $8::boolean THEN c.k_sort_order END DESC,
        CASE WHEN NOT $8::boolean THEN c.k_created_at END ASC NULLS FIRST,
        CASE WHEN $8::boolean THEN c.k_created_at END DESC NULLS LAST,
        CASE WHEN NOT $8::boolean THEN c.k_key END COLLATE checklist.ticket_label_order ASC,
        CASE WHEN $8::boolean THEN c.k_key END COLLATE checklist.ticket_label_order DESC,
        CASE WHEN NOT $8::boolean THEN c.k_id END COLLATE "C" ASC,
        CASE WHEN $8::boolean THEN c.k_id END COLLATE "C" DESC,
        CASE WHEN NOT $8::boolean THEN c.project_id END COLLATE "C" ASC,
        CASE WHEN $8::boolean THEN c.project_id END COLLATE "C" DESC
    LIMIT $9
), ordered_chosen AS (
    SELECT ch.*, row_number() OVER () AS ord FROM chosen ch
)
SELECT (SELECT count(*) FROM surface) AS scoped,
       (SELECT count(*) FROM matching) AS matched,
       COALESCE((SELECT jsonb_agg(jsonb_build_object(
           'project_id', ch.project_id, 'id', ch.id, 'group_id', ch.group_id,
           'group_matched', COALESCE(g.matched, 0),
           'cursor', jsonb_build_object(
               'kind_rank', ch.kind_rank, 'triage_label', ch.k_triage_label, 'group_id', ch.k_group_id,
               'row_rank', ch.row_rank, 'archived', ch.k_archived, 'category_rank', ch.k_category_rank,
               'group_label', ch.k_group_label, 'storage_order', ch.k_storage_order,
               'updated_at', to_jsonb(ch.k_updated_at) #>> '{}', 'priority_rank', ch.k_priority_rank,
               'sort_order', ch.k_sort_order, 'created_at', to_jsonb(ch.k_created_at) #>> '{}',
               'ticket_key', ch.k_key, 'id', ch.k_id, 'project_id', ch.project_id
           )
       ) ORDER BY ch.ord) FROM ordered_chosen ch
          LEFT JOIN group_matches g ON g.project_id = ch.project_id AND g.triage_id = ch.group_id), '[]'::jsonb) AS window,
       (SELECT fits FROM search_budget) AS search_fits
