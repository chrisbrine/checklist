-- The first verified Codex desktop dispatch pass sets the activation boundary.
ALTER TABLE checklist.installation ADD COLUMN codex_desktop_activated_at timestamptz;
