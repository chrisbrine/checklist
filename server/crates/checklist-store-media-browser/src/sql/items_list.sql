, meta_cfg AS MATERIALIZED (
    SELECT mb.dismissed, mb.schema, mb.round_title,
           (SELECT f FROM jsonb_array_elements(mb.schema->'fields') f WHERE f->>'id' = $11 LIMIT 1) AS g0_def,
           (SELECT f FROM jsonb_array_elements(mb.schema->'fields') f WHERE f->>'id' = $12 LIMIT 1) AS g1_def,
           (SELECT f FROM jsonb_array_elements(mb.schema->'fields') f WHERE f->>'id' = $13 LIMIT 1) AS s0_def,
           (SELECT f FROM jsonb_array_elements(mb.schema->'fields') f WHERE f->>'id' = $16 LIMIT 1) AS s1_def,
           (SELECT f FROM jsonb_array_elements(mb.schema->'fields') f WHERE f->>'id' = $19 LIMIT 1) AS s2_def
    FROM meta_base mb
), base_filtered AS MATERIALIZED (
    SELECT l.*,
           CASE WHEN $11::text IS NOT NULL AND mc.g0_def->>'kind' = 'choice' AND l.metadata ? $11
                THEN COALESCE((SELECT ord::bigint FROM jsonb_array_elements_text(mc.g0_def->'choices') WITH ORDINALITY c(v, ord) WHERE c.v = l.metadata->>$11 LIMIT 1), 2147483647) END AS g0_ch,
           CASE WHEN $11::text IS NOT NULL AND mc.g0_def->>'kind' = 'number' AND jsonb_typeof(l.metadata->$11) = 'number' THEN (l.metadata->>$11)::numeric END AS g0_num,
           CASE WHEN $11::text IS NOT NULL AND mc.g0_def->>'kind' = 'boolean' AND jsonb_typeof(l.metadata->$11) = 'boolean' THEN (l.metadata->>$11)::boolean END AS g0_bool,
           CASE WHEN $11::text IS NOT NULL AND mc.g0_def->>'kind' NOT IN ('choice', 'number', 'boolean') THEN l.metadata->>$11 END AS g0_txt,
           CASE WHEN $12::text IS NOT NULL AND mc.g1_def->>'kind' = 'choice' AND l.metadata ? $12
                THEN COALESCE((SELECT ord::bigint FROM jsonb_array_elements_text(mc.g1_def->'choices') WITH ORDINALITY c(v, ord) WHERE c.v = l.metadata->>$12 LIMIT 1), 2147483647) END AS g1_ch,
           CASE WHEN $12::text IS NOT NULL AND mc.g1_def->>'kind' = 'number' AND jsonb_typeof(l.metadata->$12) = 'number' THEN (l.metadata->>$12)::numeric END AS g1_num,
           CASE WHEN $12::text IS NOT NULL AND mc.g1_def->>'kind' = 'boolean' AND jsonb_typeof(l.metadata->$12) = 'boolean' THEN (l.metadata->>$12)::boolean END AS g1_bool,
           CASE WHEN $12::text IS NOT NULL AND mc.g1_def->>'kind' NOT IN ('choice', 'number', 'boolean') THEN l.metadata->>$12 END AS g1_txt,
           CASE WHEN $13::text IS NOT NULL AND $15 = 'declared_choice_order' AND l.metadata ? $13
                THEN COALESCE((SELECT ord::bigint FROM jsonb_array_elements_text(mc.s0_def->'choices') WITH ORDINALITY c(v, ord) WHERE c.v = l.metadata->>$13 LIMIT 1), 2147483647) END AS s0_ch,
           CASE WHEN $13::text IS NOT NULL AND $15 <> 'declared_choice_order' AND mc.s0_def->>'kind' = 'number' AND jsonb_typeof(l.metadata->$13) = 'number' THEN (l.metadata->>$13)::numeric END AS s0_num,
           CASE WHEN $13::text IS NOT NULL AND $15 <> 'declared_choice_order' AND mc.s0_def->>'kind' = 'boolean' AND jsonb_typeof(l.metadata->$13) = 'boolean' THEN (l.metadata->>$13)::boolean END AS s0_bool,
           CASE WHEN $13::text IS NOT NULL AND $15 <> 'declared_choice_order' AND mc.s0_def->>'kind' NOT IN ('number', 'boolean') THEN l.metadata->>$13 END AS s0_txt,
           CASE WHEN $16::text IS NOT NULL AND $18 = 'declared_choice_order' AND l.metadata ? $16
                THEN COALESCE((SELECT ord::bigint FROM jsonb_array_elements_text(mc.s1_def->'choices') WITH ORDINALITY c(v, ord) WHERE c.v = l.metadata->>$16 LIMIT 1), 2147483647) END AS s1_ch,
           CASE WHEN $16::text IS NOT NULL AND $18 <> 'declared_choice_order' AND mc.s1_def->>'kind' = 'number' AND jsonb_typeof(l.metadata->$16) = 'number' THEN (l.metadata->>$16)::numeric END AS s1_num,
           CASE WHEN $16::text IS NOT NULL AND $18 <> 'declared_choice_order' AND mc.s1_def->>'kind' = 'boolean' AND jsonb_typeof(l.metadata->$16) = 'boolean' THEN (l.metadata->>$16)::boolean END AS s1_bool,
           CASE WHEN $16::text IS NOT NULL AND $18 <> 'declared_choice_order' AND mc.s1_def->>'kind' NOT IN ('number', 'boolean') THEN l.metadata->>$16 END AS s1_txt,
           CASE WHEN $19::text IS NOT NULL AND $21 = 'declared_choice_order' AND l.metadata ? $19
                THEN COALESCE((SELECT ord::bigint FROM jsonb_array_elements_text(mc.s2_def->'choices') WITH ORDINALITY c(v, ord) WHERE c.v = l.metadata->>$19 LIMIT 1), 2147483647) END AS s2_ch,
           CASE WHEN $19::text IS NOT NULL AND $21 <> 'declared_choice_order' AND mc.s2_def->>'kind' = 'number' AND jsonb_typeof(l.metadata->$19) = 'number' THEN (l.metadata->>$19)::numeric END AS s2_num,
           CASE WHEN $19::text IS NOT NULL AND $21 <> 'declared_choice_order' AND mc.s2_def->>'kind' = 'boolean' AND jsonb_typeof(l.metadata->$19) = 'boolean' THEN (l.metadata->>$19)::boolean END AS s2_bool,
           CASE WHEN $19::text IS NOT NULL AND $21 <> 'declared_choice_order' AND mc.s2_def->>'kind' NOT IN ('number', 'boolean') THEN l.metadata->>$19 END AS s2_txt
    FROM matched_items l
    CROSS JOIN meta_cfg mc
), base_ordered AS MATERIALIZED (
    SELECT bf.*,
           row_number() OVER (ORDER BY
               bf.g0_ch ASC NULLS LAST, bf.g0_num ASC NULLS LAST, bf.g0_bool ASC NULLS LAST, bf.g0_txt COLLATE "C" ASC NULLS LAST,
               bf.g1_ch ASC NULLS LAST, bf.g1_num ASC NULLS LAST, bf.g1_bool ASC NULLS LAST, bf.g1_txt COLLATE "C" ASC NULLS LAST,
               bf.s0_ch ASC NULLS LAST,
               CASE WHEN $15 = 'ascending' THEN bf.s0_num END ASC NULLS LAST,
               CASE WHEN $15 = 'descending' THEN bf.s0_num END DESC NULLS LAST,
               CASE WHEN $15 = 'ascending' THEN bf.s0_bool END ASC NULLS LAST,
               CASE WHEN $15 = 'descending' THEN bf.s0_bool END DESC NULLS LAST,
               CASE WHEN $15 = 'ascending' THEN bf.s0_txt END COLLATE "C" ASC NULLS LAST,
               CASE WHEN $15 = 'descending' THEN bf.s0_txt END COLLATE "C" DESC NULLS LAST,
               CASE WHEN $14 = 'title' AND $15 = 'ascending' THEN bf.title END COLLATE "C" ASC NULLS LAST,
               CASE WHEN $14 = 'title' AND $15 = 'descending' THEN bf.title END COLLATE "C" DESC NULLS LAST,
               CASE WHEN $14 = 'order' AND $15 = 'ascending' THEN bf.item_order END ASC NULLS LAST,
               CASE WHEN $14 = 'order' AND $15 = 'descending' THEN bf.item_order END DESC NULLS LAST,
               bf.s1_ch ASC NULLS LAST,
               CASE WHEN $18 = 'ascending' THEN bf.s1_num END ASC NULLS LAST,
               CASE WHEN $18 = 'descending' THEN bf.s1_num END DESC NULLS LAST,
               CASE WHEN $18 = 'ascending' THEN bf.s1_bool END ASC NULLS LAST,
               CASE WHEN $18 = 'descending' THEN bf.s1_bool END DESC NULLS LAST,
               CASE WHEN $18 = 'ascending' THEN bf.s1_txt END COLLATE "C" ASC NULLS LAST,
               CASE WHEN $18 = 'descending' THEN bf.s1_txt END COLLATE "C" DESC NULLS LAST,
               CASE WHEN $17 = 'title' AND $18 = 'ascending' THEN bf.title END COLLATE "C" ASC NULLS LAST,
               CASE WHEN $17 = 'title' AND $18 = 'descending' THEN bf.title END COLLATE "C" DESC NULLS LAST,
               CASE WHEN $17 = 'order' AND $18 = 'ascending' THEN bf.item_order END ASC NULLS LAST,
               CASE WHEN $17 = 'order' AND $18 = 'descending' THEN bf.item_order END DESC NULLS LAST,
               bf.s2_ch ASC NULLS LAST,
               CASE WHEN $21 = 'ascending' THEN bf.s2_num END ASC NULLS LAST,
               CASE WHEN $21 = 'descending' THEN bf.s2_num END DESC NULLS LAST,
               CASE WHEN $21 = 'ascending' THEN bf.s2_bool END ASC NULLS LAST,
               CASE WHEN $21 = 'descending' THEN bf.s2_bool END DESC NULLS LAST,
               CASE WHEN $21 = 'ascending' THEN bf.s2_txt END COLLATE "C" ASC NULLS LAST,
               CASE WHEN $21 = 'descending' THEN bf.s2_txt END COLLATE "C" DESC NULLS LAST,
               CASE WHEN $20 = 'title' AND $21 = 'ascending' THEN bf.title END COLLATE "C" ASC NULLS LAST,
               CASE WHEN $20 = 'title' AND $21 = 'descending' THEN bf.title END COLLATE "C" DESC NULLS LAST,
               CASE WHEN $20 = 'order' AND $21 = 'ascending' THEN bf.item_order END ASC NULLS LAST,
               CASE WHEN $20 = 'order' AND $21 = 'descending' THEN bf.item_order END DESC NULLS LAST,
               bf.id COLLATE "C" ASC
           ) AS list_pos
    FROM base_filtered bf
), shown_grouped AS MATERIALIZED (
    SELECT bo.*,
           CASE WHEN $11::text IS NOT NULL
                THEN count(*) OVER (PARTITION BY bo.metadata->$11) ELSE 0 END AS g0_count,
           CASE WHEN $12::text IS NOT NULL
                THEN count(*) OVER (PARTITION BY bo.metadata->$11, bo.metadata->$12) ELSE 0 END AS g1_count
    FROM base_ordered bo
    WHERE cardinality($10::text[]) = 0 OR bo.disposition = ANY($10::text[])
), page_slice AS (
    SELECT sg.list_pos, sg.id, sg.revision, sg.target_id, sg.published, sg.ready, sg.metadata,
           sg.title, sg.item_order, sg.disposition, sg.g0_count, sg.g1_count, sg.decision_id,
           sg.basis, sg.lineage,
           t.id::text AS task_id, t.key::text AS task_key, t.title AS task_title, s.name AS task_status_name
    FROM shown_grouped sg
    LEFT JOIN checklist.tickets t
      ON $24 AND (t.project_id, t.id) = ($1, sg.item_task_id)
     AND NOT t.trashed AND NOT t.purged
    LEFT JOIN checklist.statuses s ON (s.project_id, s.id) = (t.project_id, t.status_id)
    WHERE sg.list_pos > $23
    ORDER BY sg.list_pos ASC
    LIMIT $22
), totals AS (
    SELECT count(*)::bigint AS total,
           count(*) FILTER (WHERE disposition = 'pending')::bigint AS pending,
           count(*) FILTER (WHERE disposition = 'accepted')::bigint AS accepted,
           count(*) FILTER (WHERE disposition = 'changes_requested')::bigint AS changes_requested,
           count(*) FILTER (WHERE disposition = 'needs_look')::bigint AS needs_look,
           count(*) FILTER (WHERE disposition = 'stale')::bigint AS stale,
           count(*) FILTER (WHERE disposition = 'excluded')::bigint AS excluded
    FROM base_ordered
)
SELECT (SELECT valid FROM schema_check) AS schema_valid,
       ($5::text IS NULL OR EXISTS (SELECT 1 FROM same_target)) AS same_as_found,
       mc.round_title,
       mc.schema,
       mc.dismissed,
       jsonb_build_object(
           'total', tot.total::text,
           'shown', (SELECT count(*)::text FROM shown_grouped),
           'pending', tot.pending::text,
           'accepted', tot.accepted::text,
           'changes_requested', tot.changes_requested::text,
           'needs_look', tot.needs_look::text,
           'stale', tot.stale::text,
           'excluded', tot.excluded::text
       ) AS counts_json,
       CASE WHEN $23 = 0 AND tot.total <= 200 THEN COALESCE((
           SELECT jsonb_agg(jsonb_build_object('id', bo.id, 'title', bo.title, 'disposition', bo.disposition) ORDER BY bo.list_pos)
           FROM base_ordered bo
       ), '[]'::jsonb) ELSE '[]'::jsonb END AS marks_json,
       COALESCE((
           SELECT jsonb_agg(jsonb_build_object(
               'list_pos', ps.list_pos,
               'id', ps.id, 'revision', ps.revision, 'target_id', ps.target_id,
               'published', ps.published, 'ready', ps.ready, 'metadata', ps.metadata,
               'title', ps.title, 'item_order', ps.item_order, 'disposition', ps.disposition,
               'g0_count', ps.g0_count, 'g1_count', ps.g1_count,
               'decision_id', ps.decision_id, 'basis', ps.basis, 'lineage', ps.lineage,
               'task_id', ps.task_id, 'task_key', ps.task_key, 'task_title', ps.task_title,
               'task_status_name', ps.task_status_name
           ) ORDER BY ps.list_pos)
           FROM page_slice ps
       ), '[]'::jsonb) AS rows_json
FROM round_ctx r
CROSS JOIN meta_cfg mc
CROSS JOIN totals tot
