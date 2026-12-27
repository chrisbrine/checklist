-- Overview summary snapshot-paged open ticket search (omitting Triage units).
-- Note bodies are searched ONLY for projects where caller holds `ticket_detail_read` ($2)
-- and only on owner-visible non-invalid messages, under the 10,000-note / 16 MiB budget.
-- $1 ticket_projects (text[]), $2 detail_projects (text[]), $3 trimmed_query (text),
-- $4 like_pattern (text), $5 locale (text), $6 offset (bigint), $7 limit (bigint).
WITH open_tickets AS MATERIALIZED (
    SELECT t.project_id, t.id, t.key, t.revision, t.title, CASE WHEN t.project_id = ANY($2::text[]) THEN t.brief END AS brief, t.readiness,
           t.sort_order, t.created_at, t.status_id,
           s.category, s.name AS status_name, p.name AS project_name,
           checklist.ticket_counter_category(t.readiness, s.category) AS display_category
    FROM checklist.tickets t
    JOIN checklist.projects p ON p.id = t.project_id
    JOIN checklist.statuses s ON (s.project_id, s.id) = (t.project_id, t.status_id)
    WHERE t.project_id = ANY($1::text[])
      AND NOT p.archived
      AND NOT t.purged
      AND NOT t.trashed
      AND NOT t.archived
      AND COALESCE(s.category, '') NOT IN ('done', 'completed', 'canceled', 'cancelled')
),
search_notes AS MATERIALIZED (
    SELECT n.*, octet_length(n.body)::bigint + 1 AS bytes
    FROM open_tickets f
    CROSS JOIN LATERAL (
        SELECT m.project_id, m.task_id, m.storage_order, m.body
        FROM checklist.messages m
        LEFT JOIN checklist.conversations c ON (c.project_id, c.id) = (m.project_id, m.conversation_id)
        WHERE (m.project_id, m.task_id) = (f.project_id, f.id)
          AND m.triage_id IS NULL AND m.epic_id IS NULL
          AND NOT COALESCE(m.details->'canonical_record_invalid' = 'true'::jsonb, false)
          AND (/*OWNER_VISIBLE_MESSAGE*/)
        LIMIT 10001
    ) n
    WHERE $3::text <> '' AND f.project_id = ANY($2::text[])
    LIMIT 10001
),
search_budget AS MATERIALIZED (
    SELECT count(*) <= 10000
           AND COALESCE(sum(bytes), 0) <= 16 * 1024 * 1024 AS fits
    FROM search_notes
),
note_bodies AS MATERIALIZED (
    SELECT sn.project_id, sn.task_id,
           string_agg(sn.body, ' ' ORDER BY sn.storage_order) AS bodies
    FROM search_notes sn, search_budget b
    WHERE b.fits
    GROUP BY sn.project_id, sn.task_id
),
needle AS MATERIALIZED (
    SELECT $3::text AS text, plan.folded, plan.gaps, plan.wide, plan.pieces
    FROM checklist.ticket_search_plan($3::text, $5::text) plan
),
matching AS MATERIALIZED (
    SELECT f.project_id::text AS project_id,
           f.id::text AS id,
           f.revision::bigint AS revision,
           COALESCE(f.key, '')::text AS ticket_key,
           COALESCE(f.sort_order, 1)::bigint AS sort_order,
           f.created_at AS created_at,
           (CASE f.display_category
               WHEN 'active' THEN 0 WHEN 'review' THEN 1
               WHEN 'ready' THEN 2 WHEN 'queued' THEN 3 WHEN 'blocked' THEN 4
               WHEN 'parked' THEN 5 WHEN 'draft' THEN 6
               WHEN 'done' THEN 7 WHEN 'canceled' THEN 8 ELSE 99 END)::smallint AS category_rank,
           CASE WHEN f.display_category = 'draft' THEN 'Drafts'
                WHEN f.display_category = 'active' THEN 'Active'
                ELSE COALESCE(f.status_name, f.category, '') END AS group_label
    FROM open_tickets f
    CROSS JOIN needle
    LEFT JOIN note_bodies nb
      ON needle.text <> '' AND nb.project_id = f.project_id AND nb.task_id = f.id
    WHERE needle.text = ''
       OR checklist.ticket_matches(
            COALESCE(f.title, '') || ' ' || COALESCE(f.key, '') || ' ' ||
            COALESCE(f.brief, '') || ' ' || f.project_name || COALESCE(' ' || nb.bodies, ''),
            needle.folded, $4::text, needle.gaps, $5::text, needle.wide, needle.pieces
          )
),
ranked AS (
    SELECT project_id, id, revision,
           row_number() OVER (ORDER BY category_rank, group_label COLLATE "C", sort_order,
                 created_at ASC NULLS FIRST, ticket_key COLLATE checklist.ticket_label_order,
                 id COLLATE "C", project_id COLLATE "C") AS ordinal
    FROM matching
)
SELECT count(*) AS matched,
       coalesce(encode(checklist.owner_inbox_digest(
           sha256(convert_to(jsonb_build_array(project_id, id, revision)::text, 'UTF8'))
           ORDER BY ordinal), 'hex'), '') AS basis,
       coalesce(jsonb_agg(jsonb_build_array(project_id, id) ORDER BY ordinal)
           FILTER (WHERE ordinal > $6 AND ordinal <= $6 + $7), '[]'::jsonb) AS "window",
       (SELECT fits FROM search_budget) AS search_fits
FROM ranked
