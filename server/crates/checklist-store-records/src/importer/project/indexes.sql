-- The captured membership has no native link history. Use the same
-- baseline as the migration that introduced the membership index.
UPDATE checklist.media_terminal_links SET linked_at='-infinity' WHERE unlinked_at IS NULL;

-- Source cursor seals do not survive the move. Start destination scopes
-- at the normal empty frontier after import triggers have built the indexes.
DELETE FROM checklist.agents_scope_revision;
