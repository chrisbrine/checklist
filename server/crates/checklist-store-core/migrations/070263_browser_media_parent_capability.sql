-- CL-893: allow media_read as parent_capability on browser read holds so legal
-- [ProjectsRead, MediaRead] readers can lease and fetch media originals without NeedsYouRead.
ALTER TABLE checklist.identity_browser_read_holds
    DROP CONSTRAINT identity_browser_read_holds_parent_capability_check,
    ADD CONSTRAINT identity_browser_read_holds_parent_capability_check
        CHECK (parent_capability IN (
            'projects_read', 'ticket_detail_read', 'needs_you_read', 'media_read'
        ));
