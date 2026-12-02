-- Keep selected backup history bounded across local and installation-wide events.
CREATE INDEX events_backup_history_idx ON checklist.events(project_id,seq)
    WHERE kind='backup_created';
