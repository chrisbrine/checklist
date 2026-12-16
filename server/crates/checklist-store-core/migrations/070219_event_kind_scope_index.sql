-- Keep event fences off long seq walks (CL-690). Swift-era imports left most events
-- without an entity kind, so max(seq) filtered by kind walked every imported row of
-- each month partition, and a newest-event probe could walk a whole month's seq index.
-- Readers probe these indexes with `ORDER BY -seq LIMIT 1`. Only these indexes supply
-- that order; with a plain seq order the planner may walk a mostly typed month's seq
-- index instead. Each partition receives both indexes.

-- Newest typed event per (project, kind). Readers repeat `entity_kind IS NOT NULL`, so
-- even a generic prepared plan can prove the predicate.
CREATE INDEX events_kind_scope_idx ON checklist.events(project_id,entity_kind,(-seq))
    WHERE entity_kind IS NOT NULL;

-- Newest event of any kind per project, or installation-wide (project_id IS NULL, read
-- with `ORDER BY project_id,-seq`). INCLUDE (seq) lets the probe read only the index.
CREATE INDEX events_scope_newest_idx ON checklist.events(project_id,(-seq)) INCLUDE (seq);
