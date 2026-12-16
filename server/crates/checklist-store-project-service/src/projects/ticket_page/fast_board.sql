-- Single-query index-backed keyset board page for unfiltered status-grouped manual
-- views (CL-695). Reads O(1) totals from `ticket_category_counters`, triages via
-- `triages_board_order_idx` + `triage_current_members_idx`, and ordinary tickets via
-- `tickets_board_status_order_idx` with per-bucket `LIMIT`.
--
-- $1 projects, $2 surface_is_archived, $3 include_triages,
-- $4 cursor jsonb (nullable), $5 backward, $6 limit.
WITH counts_src AS MATERIALIZED (
    SELECT project_id, status_category, sum(ticket_count)::bigint AS cnt
    FROM checklist.ticket_category_counters
    WHERE project_id = ANY($1::text[])
      AND bucket = ANY(CASE WHEN $2::boolean THEN ARRAY['closed','archived'] ELSE ARRAY['open'] END)
    GROUP BY project_id, status_category
    HAVING sum(ticket_count) > 0
), cat_totals AS (
    SELECT status_category, sum(cnt)::bigint AS cnt FROM counts_src GROUP BY status_category
), active_triages AS MATERIALIZED (
    SELECT g.project_id, g.id, g.name
    FROM checklist.triages g
    WHERE $3::boolean
      AND ($4::jsonb IS NULL OR $5::boolean OR ($4::jsonb->>'kind_rank')::smallint = 0)
      AND g.project_id = ANY($1::text[])
      AND ($2::boolean OR NOT g.archived)
), triage_members AS MATERIALIZED (
    SELECT g.project_id, g.id AS group_id, g.name AS triage_label,
           t.id, t.key, t.archived, t.sort_order, t.created_at,
           s.name AS status_name, s.category,
           checklist.ticket_counter_category(t.readiness, s.category) AS display_category
    FROM active_triages g
    JOIN checklist.triage_memberships m
      ON m.project_id = g.project_id AND m.triage_id = g.id AND m.exited_at IS NULL
    JOIN checklist.tickets t
      ON t.project_id = m.project_id AND t.id = m.task_id
     AND NOT t.purged AND NOT t.trashed
    LEFT JOIN checklist.statuses s ON s.project_id = t.project_id AND s.id = t.status_id
    WHERE (t.archived OR COALESCE(s.category IN ('done','completed','canceled','cancelled'), false))
          = $2::boolean
), triage_counts AS MATERIALIZED (
    SELECT project_id, group_id, triage_label, count(*)::bigint AS matched
    FROM triage_members GROUP BY project_id, group_id, triage_label
), triage_raw AS (
    SELECT c.project_id::text, NULL::text AS id, c.group_id::text, c.matched AS group_matched,
           0::smallint AS kind_rank, c.triage_label AS k_triage_label, c.group_id::text AS k_group_id,
           0::smallint AS row_rank, false AS k_archived, 0::smallint AS k_category_rank,
           ''::text AS k_group_label, 0::bigint AS k_sort_order,
           NULL::timestamptz AS k_created_at, ''::text AS k_key, ''::text AS k_id
    FROM triage_counts c
    UNION ALL
    SELECT m.project_id::text, m.id::text, m.group_id::text, c.matched,
           0::smallint, m.triage_label, m.group_id::text, 1::smallint, m.archived,
           (CASE m.display_category WHEN 'active' THEN 0 WHEN 'review' THEN 1
             WHEN 'ready' THEN 2 WHEN 'queued' THEN 3 WHEN 'blocked' THEN 4
             WHEN 'parked' THEN 5 WHEN 'draft' THEN 6 WHEN 'done' THEN 7
             WHEN 'canceled' THEN 8 ELSE 99 END)::smallint,
           CASE WHEN m.display_category = 'draft' AND NOT m.archived THEN 'Drafts'
                WHEN m.display_category = 'active' AND NOT m.archived THEN 'Active' ELSE
             CASE WHEN m.archived THEN 'Archived · ' ELSE '' END ||
             CASE WHEN m.display_category = 'draft' THEN 'Draft'
              WHEN m.display_category = 'done' THEN CASE WHEN lower(COALESCE(m.status_name,'')) IN ('','done','completed') THEN 'Done' ELSE 'Done · ' || m.status_name END
              WHEN m.display_category = 'canceled' THEN CASE WHEN lower(COALESCE(m.status_name,'')) IN ('','canceled','cancelled') THEN 'Canceled' ELSE 'Canceled · ' || m.status_name END
              ELSE COALESCE(m.status_name, m.category, '') END END,
           COALESCE(m.sort_order, 1), m.created_at, m.key, m.id::text
    FROM triage_members m JOIN triage_counts c USING (project_id, group_id)
), triage_units AS (
    SELECT r.* FROM triage_raw r
    WHERE $4::jsonb IS NULL
       OR ($5::boolean AND (($4::jsonb->>'kind_rank')::smallint > 0 OR
           (r.k_triage_label COLLATE checklist.ticket_label_order, r.k_group_id COLLATE "C",
            r.row_rank, r.k_archived, r.k_category_rank, r.k_group_label COLLATE "C",
            r.k_sort_order, COALESCE(r.k_created_at, '-infinity'::timestamptz),
            r.k_key COLLATE checklist.ticket_label_order, r.k_id COLLATE "C", r.project_id COLLATE "C")
           < (($4::jsonb->>'triage_label') COLLATE checklist.ticket_label_order, ($4::jsonb->>'group_id') COLLATE "C",
              ($4::jsonb->>'row_rank')::smallint, ($4::jsonb->>'archived')::boolean,
              ($4::jsonb->>'category_rank')::smallint, ($4::jsonb->>'group_label') COLLATE "C",
              ($4::jsonb->>'sort_order')::bigint, COALESCE(($4::jsonb->>'created_at')::timestamptz, '-infinity'::timestamptz),
              ($4::jsonb->>'ticket_key') COLLATE checklist.ticket_label_order, ($4::jsonb->>'id') COLLATE "C",
              ($4::jsonb->>'project_id') COLLATE "C")))
       OR (NOT $5::boolean AND ($4::jsonb->>'kind_rank')::smallint = 0 AND
           (r.k_triage_label COLLATE checklist.ticket_label_order, r.k_group_id COLLATE "C",
            r.row_rank, r.k_archived, r.k_category_rank, r.k_group_label COLLATE "C",
            r.k_sort_order, COALESCE(r.k_created_at, '-infinity'::timestamptz),
            r.k_key COLLATE checklist.ticket_label_order, r.k_id COLLATE "C", r.project_id COLLATE "C")
           > (($4::jsonb->>'triage_label') COLLATE checklist.ticket_label_order, ($4::jsonb->>'group_id') COLLATE "C",
              ($4::jsonb->>'row_rank')::smallint, ($4::jsonb->>'archived')::boolean,
              ($4::jsonb->>'category_rank')::smallint, ($4::jsonb->>'group_label') COLLATE "C",
              ($4::jsonb->>'sort_order')::bigint, COALESCE(($4::jsonb->>'created_at')::timestamptz, '-infinity'::timestamptz),
              ($4::jsonb->>'ticket_key') COLLATE checklist.ticket_label_order, ($4::jsonb->>'id') COLLATE "C",
              ($4::jsonb->>'project_id') COLLATE "C"))
    ORDER BY
        r.k_triage_label COLLATE checklist.ticket_label_order /*DIR*/,
        r.k_group_id COLLATE "C" /*DIR*/,
        r.row_rank /*DIR*/,
        r.k_archived /*DIR*/,
        r.k_category_rank /*DIR*/,
        r.k_group_label COLLATE "C" /*DIR*/,
        r.k_sort_order /*DIR*/,
        r.k_created_at /*DIR*/ /*NULLS*/,
        r.k_key COLLATE checklist.ticket_label_order /*DIR*/,
        r.k_id COLLATE "C" /*DIR*/,
        r.project_id COLLATE "C" /*DIR*/
    LIMIT $6
), buckets_raw AS (
    SELECT s.project_id, s.id AS status_id, d.is_draft, a.archived,
           (CASE dc.cat WHEN 'active' THEN 0 WHEN 'review' THEN 1
             WHEN 'ready' THEN 2 WHEN 'queued' THEN 3 WHEN 'blocked' THEN 4
             WHEN 'parked' THEN 5 WHEN 'draft' THEN 6 WHEN 'done' THEN 7
             WHEN 'canceled' THEN 8 ELSE 99 END)::smallint AS category_rank,
           CASE WHEN dc.cat = 'draft' AND NOT a.archived THEN 'Drafts'
                WHEN dc.cat = 'active' AND NOT a.archived THEN 'Active' ELSE
             CASE WHEN a.archived THEN 'Archived · ' ELSE '' END ||
             CASE WHEN dc.cat = 'draft' THEN 'Draft'
              WHEN dc.cat = 'done' THEN CASE WHEN lower(COALESCE(s.name,'')) IN ('','done','completed') THEN 'Done' ELSE 'Done · ' || s.name END
              WHEN dc.cat = 'canceled' THEN CASE WHEN lower(COALESCE(s.name,'')) IN ('','canceled','cancelled') THEN 'Canceled' ELSE 'Canceled · ' || s.name END
              ELSE COALESCE(s.name, s.category, '') END END AS display_label
    FROM checklist.statuses s
    CROSS JOIN (VALUES (false), (true)) AS d(is_draft)
    CROSS JOIN (VALUES (false), (true)) AS a(archived)
    CROSS JOIN LATERAL (SELECT checklist.ticket_counter_category(CASE WHEN d.is_draft THEN 'draft' ELSE 'ready' END, s.category) AS cat) dc
    WHERE ($4::jsonb IS NULL OR NOT $5::boolean OR ($4::jsonb->>'kind_rank')::smallint = 1)
      AND s.project_id = ANY($1::text[])
      AND (a.archived OR COALESCE(s.category IN ('done','completed','canceled','cancelled'), false)) = $2::boolean
      AND EXISTS (SELECT 1 FROM counts_src cs WHERE cs.project_id = s.project_id AND cs.status_category = dc.cat)
), buckets AS MATERIALIZED (
    SELECT b.*,
           ($4::jsonb IS NOT NULL AND ($4::jsonb->>'kind_rank')::smallint = 1
            AND b.archived = ($4::jsonb->>'archived')::boolean
            AND b.category_rank = ($4::jsonb->>'category_rank')::smallint
            AND b.display_label COLLATE "C" = ($4::jsonb->>'group_label') COLLATE "C") AS is_edge
    FROM buckets_raw b
    WHERE $4::jsonb IS NULL
       OR ($4::jsonb->>'kind_rank')::smallint <> 1
       OR (NOT $5::boolean AND (b.archived, b.category_rank, b.display_label COLLATE "C")
           >= (($4::jsonb->>'archived')::boolean, ($4::jsonb->>'category_rank')::smallint, ($4::jsonb->>'group_label') COLLATE "C"))
       OR ($5::boolean AND (b.archived, b.category_rank, b.display_label COLLATE "C")
           <= (($4::jsonb->>'archived')::boolean, ($4::jsonb->>'category_rank')::smallint, ($4::jsonb->>'group_label') COLLATE "C"))
), ordinary_units AS (
    SELECT t.project_id::text, t.id::text, NULL::text AS group_id, 0::bigint AS group_matched,
           1::smallint AS kind_rank, ''::text AS k_triage_label, ''::text AS k_group_id,
           1::smallint AS row_rank, b.archived AS k_archived, b.category_rank AS k_category_rank,
           b.display_label AS k_group_label, COALESCE(t.sort_order, 1) AS k_sort_order,
           t.created_at AS k_created_at, t.key::text AS k_key, t.id::text AS k_id
    FROM buckets b
    CROSS JOIN LATERAL (
        SELECT t.project_id, t.id, t.key, t.sort_order, t.created_at
        FROM checklist.tickets t
        WHERE t.project_id = b.project_id AND t.archived = b.archived
          AND t.status_id = b.status_id AND (t.readiness = 'draft') = b.is_draft
          AND NOT t.purged AND NOT t.trashed
          AND (NOT b.is_edge OR (
              COALESCE(t.sort_order, 1) /*OP*/= ($4::jsonb->>'sort_order')::bigint
              AND (COALESCE(t.sort_order, 1), COALESCE(t.created_at, '-infinity'::timestamptz),
                   t.key COLLATE checklist.ticket_label_order, t.id COLLATE "C", t.project_id COLLATE "C")
                /*OP*/ (($4::jsonb->>'sort_order')::bigint, COALESCE(($4::jsonb->>'created_at')::timestamptz, '-infinity'::timestamptz),
                   ($4::jsonb->>'ticket_key') COLLATE checklist.ticket_label_order,
                   ($4::jsonb->>'id') COLLATE "C", ($4::jsonb->>'project_id') COLLATE "C")
          ))
          AND (NOT $3::boolean OR NOT EXISTS (
              SELECT 1 FROM checklist.triage_memberships m
              JOIN checklist.triages g ON g.project_id = m.project_id AND g.id = m.triage_id
              WHERE m.project_id = t.project_id AND m.task_id = t.id
                AND m.exited_at IS NULL AND ($2::boolean OR NOT g.archived)
          ))
        ORDER BY COALESCE(t.sort_order, 1) /*DIR*/, t.created_at /*DIR*/ /*NULLS*/,
                 t.key COLLATE checklist.ticket_label_order /*DIR*/, t.id COLLATE "C" /*DIR*/
        LIMIT $6
    ) t
    ORDER BY b.archived /*DIR*/, b.category_rank /*DIR*/, b.display_label COLLATE "C" /*DIR*/,
             COALESCE(t.sort_order, 1) /*DIR*/, t.created_at /*DIR*/ /*NULLS*/,
             t.key COLLATE checklist.ticket_label_order /*DIR*/, t.id COLLATE "C" /*DIR*/,
             t.project_id COLLATE "C" /*DIR*/
    LIMIT $6
), combined AS (
    SELECT * FROM triage_units
    UNION ALL
    SELECT * FROM ordinary_units
), chosen AS (
    SELECT c.*, row_number() OVER () AS ord FROM (
        SELECT * FROM combined
        ORDER BY
            kind_rank /*DIR*/,
            k_triage_label COLLATE checklist.ticket_label_order /*DIR*/,
            k_group_id COLLATE "C" /*DIR*/,
            row_rank /*DIR*/,
            k_archived /*DIR*/,
            k_category_rank /*DIR*/,
            k_group_label COLLATE "C" /*DIR*/,
            k_sort_order /*DIR*/,
            k_created_at /*DIR*/ /*NULLS*/,
            k_key COLLATE checklist.ticket_label_order /*DIR*/,
            k_id COLLATE "C" /*DIR*/,
            project_id COLLATE "C" /*DIR*/
        LIMIT $6
    ) c
)
SELECT COALESCE((SELECT sum(cnt)::bigint FROM cat_totals), 0) AS total,
       COALESCE((SELECT jsonb_agg(jsonb_build_object('category', status_category, 'count', cnt::text)
                 ORDER BY status_category) FROM cat_totals), '[]'::jsonb) AS categories,
       COALESCE((SELECT jsonb_agg(jsonb_build_object(
           'project_id', ch.project_id, 'id', ch.id, 'group_id', ch.group_id,
           'group_matched', ch.group_matched,
           'cursor', jsonb_build_object(
               'kind_rank', ch.kind_rank, 'triage_label', ch.k_triage_label, 'group_id', ch.k_group_id,
               'row_rank', ch.row_rank, 'archived', ch.k_archived, 'category_rank', ch.k_category_rank,
               'group_label', ch.k_group_label, 'storage_order', 0,
               'updated_at', NULL, 'priority_rank', 0, 'sort_order', ch.k_sort_order,
               'created_at', to_jsonb(ch.k_created_at) #>> '{}', 'ticket_key', ch.k_key,
               'id', ch.k_id, 'project_id', ch.project_id
           )
       ) ORDER BY ch.ord) FROM chosen ch), '[]'::jsonb) AS window
