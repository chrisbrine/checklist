CREATE FUNCTION checklist.native_proof_level(location jsonb, binding_scope text) RETURNS text
LANGUAGE sql IMMUTABLE AS $$
    SELECT CASE
        WHEN location->>'proof_level' = 'app_level' THEN 'app_level'
        WHEN binding_scope IN ('claude_cli','codex_cli') THEN 'isolated'
    END
$$;

CREATE OR REPLACE FUNCTION checklist.agents_conversation_proof_location() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    s record;
    level text;
BEGIN
    SELECT a.reported_conversation_uuid,a.conversation_proof_location,a.reported_uuid_collision,
           b.attestation->>'binding_scope' AS binding_scope INTO s
      FROM checklist.sessions a LEFT JOIN checklist.identity_broker_sessions b ON b.session_id=a.id
     WHERE a.id=NEW.session_id;
    IF NOT FOUND THEN RETURN NEW; END IF;
    IF s.conversation_proof_location IS NOT NULL OR s.reported_conversation_uuid IS NOT NULL
           OR s.reported_uuid_collision IS NOT NULL THEN
        NEW.item := NEW.item || jsonb_build_object(
            'proven_location',s.conversation_proof_location,
            'reported_location',CASE WHEN s.reported_conversation_uuid IS NOT NULL
                THEN jsonb_build_object('conversation_uuid',s.reported_conversation_uuid) END,
            'reported_uuid_collision',s.reported_uuid_collision);
    END IF;
    level := checklist.native_proof_level(s.conversation_proof_location,s.binding_scope);
    IF level IS NOT NULL THEN
        NEW.item := NEW.item || jsonb_build_object(
            'proof_level',level,
            'label',(NEW.item->>'label') || CASE level
                WHEN 'app_level' THEN ' · App-level proof'
                ELSE ' · Isolated proof' END);
    END IF;
    RETURN NEW;
END
$$;

SELECT checklist.agents_refresh_session(r.project_id,r.session_id)
FROM checklist.agents_roster_sessions r WHERE EXISTS (
    SELECT FROM checklist.identity_broker_sessions b WHERE b.session_id=r.session_id
      AND b.attestation->>'binding_scope' IN ('claude_cli','codex_cli')
);
