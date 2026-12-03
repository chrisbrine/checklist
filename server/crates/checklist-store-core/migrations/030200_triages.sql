SET LOCAL search_path TO checklist, pg_catalog;

-- One closed interval carries its one attributed exit. Open intervals have no exit.
ALTER TABLE triage_memberships ADD CONSTRAINT triage_membership_exit_complete CHECK (
    (exited_at IS NULL AND exit_id IS NULL AND exit_reason IS NULL)
    OR (exited_at IS NOT NULL AND exit_id IS NOT NULL AND exit_reason IS NOT NULL)
);
