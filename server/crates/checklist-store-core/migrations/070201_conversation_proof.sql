ALTER TABLE checklist.sessions
    ADD COLUMN reported_conversation_uuid uuid,
    ADD COLUMN conversation_proof_location checklist.small_json,
    ADD COLUMN reported_uuid_collision checklist.small_json;

CREATE UNIQUE INDEX sessions_live_reported_claude_uuid
    ON checklist.sessions(reported_conversation_uuid)
    WHERE provider='claude' AND ended_at IS NULL AND reported_conversation_uuid IS NOT NULL;

CREATE FUNCTION checklist.agents_conversation_proof_location() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    s record;
BEGIN
    SELECT reported_conversation_uuid,conversation_proof_location,reported_uuid_collision
        INTO s FROM checklist.sessions WHERE id=NEW.session_id;
    IF FOUND AND (s.conversation_proof_location IS NOT NULL
        OR s.reported_conversation_uuid IS NOT NULL OR s.reported_uuid_collision IS NOT NULL) THEN
        NEW.item := NEW.item || jsonb_build_object(
            'proven_location',s.conversation_proof_location,
            'reported_location',CASE WHEN s.reported_conversation_uuid IS NOT NULL
                THEN jsonb_build_object('conversation_uuid',s.reported_conversation_uuid) END,
            'reported_uuid_collision',s.reported_uuid_collision);
    END IF;
    RETURN NEW;
END
$$;

CREATE TRIGGER agents_conversation_proof_location
    BEFORE INSERT OR UPDATE ON checklist.agents_roster_sessions
    FOR EACH ROW EXECUTE FUNCTION checklist.agents_conversation_proof_location();
CREATE TRIGGER agents_conversation_proof_changed
    AFTER UPDATE OF reported_conversation_uuid,conversation_proof_location,reported_uuid_collision
    ON checklist.sessions
    FOR EACH ROW EXECUTE FUNCTION checklist.agents_session_changed();
