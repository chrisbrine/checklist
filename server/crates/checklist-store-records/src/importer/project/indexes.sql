-- The captured membership has no native link history. Use the same
-- baseline as the migration that introduced the membership index.
UPDATE checklist.media_terminal_links SET linked_at='-infinity' WHERE unlinked_at IS NULL;

-- Source cursor seals do not survive the move. Start destination scopes
-- at the normal empty frontier after import triggers have built the indexes.
DELETE FROM checklist.agents_scope_revision;

-- Populate O(1) event fence counters from the imported event history.
DELETE FROM checklist.event_fence_counters;
INSERT INTO checklist.event_fence_counters
    (project_id, family, max_seq, project_max_seq, owner_max_seq, event_count)
SELECT COALESCE(project_id, ''),
       '',
       max(seq),
       COALESCE(max(seq) FILTER (WHERE visibility = 'project'), 0),
       COALESCE(max(seq) FILTER (WHERE visibility IN ('project', 'owner')), 0),
       count(*)
FROM checklist.events
GROUP BY 1
UNION ALL
SELECT COALESCE(project_id, ''),
       entity_kind,
       max(seq),
       COALESCE(max(seq) FILTER (WHERE visibility = 'project'), 0),
       COALESCE(max(seq) FILTER (WHERE visibility IN ('project', 'owner')), 0),
       count(*)
FROM checklist.events
WHERE entity_kind IS NOT NULL AND entity_kind <> ''
GROUP BY 1, 2;

-- Populate O(1) ticket board category counters from the imported tickets and statuses.
DELETE FROM checklist.ticket_category_counters;
INSERT INTO checklist.ticket_category_counters
    (project_id, bucket, status_category, ticket_count)
SELECT t.project_id,
       checklist.ticket_counter_bucket(
           t.trashed,
           t.archived,
           checklist.ticket_counter_category(t.readiness, s.category)
       ),
       checklist.ticket_counter_category(t.readiness, s.category),
       count(*)
FROM checklist.tickets t
LEFT JOIN checklist.statuses s
  ON (s.project_id, s.id) = (t.project_id, t.status_id)
WHERE NOT t.purged
GROUP BY 1, 2, 3;
