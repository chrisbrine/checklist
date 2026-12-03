CREATE FUNCTION checklist.agents_session_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    k text;
    p text;
    scope record;
BEGIN
    IF TG_TABLE_NAME='sessions' THEN
        k := COALESCE(NEW.id,OLD.id);
        IF TG_OP='UPDATE' AND (OLD.details->>'label') IS DISTINCT FROM (NEW.details->>'label') THEN
            FOR scope IN SELECT DISTINCT r.project_id,r.recipient
                FROM checklist.messages m JOIN checklist.agents_received_rows r
                ON (r.project_id,r.message_id)=(m.project_id,m.id)
                WHERE m.author_session_id=k AND r.visible ORDER BY r.project_id,r.recipient
            LOOP
                PERFORM checklist.agents_bump(scope.project_id,'received',scope.recipient);
            END LOOP;
        END IF;
    ELSE
        k := COALESCE(NEW.session_id,OLD.session_id);
    END IF;
    FOR p IN SELECT project_id FROM checklist.session_projects WHERE session_id=k
        UNION SELECT project_id FROM checklist.agents_roster_sessions WHERE session_id=k
        UNION SELECT project_id FROM checklist.agents_received_rows
              WHERE TG_TABLE_NAME='sessions' AND TG_OP='INSERT' AND recipient=k AND visible
    LOOP
        PERFORM checklist.agents_refresh_session(p,k);
    END LOOP;
    RETURN NULL;
END
$$;

CREATE FUNCTION checklist.agents_link_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP<>'INSERT' THEN PERFORM checklist.agents_refresh_session(OLD.project_id,OLD.session_id); END IF;
    IF TG_OP<>'DELETE' THEN PERFORM checklist.agents_refresh_session(NEW.project_id,NEW.session_id); END IF;
    RETURN NULL;
END
$$;

CREATE FUNCTION checklist.agents_machine_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    k text;
    link record;
BEGIN
    IF TG_TABLE_NAME='issuer_bindings' THEN
        IF COALESCE(NEW.kind,OLD.kind)<>'machine' THEN RETURN NULL; END IF;
        k := COALESCE(NEW.id,OLD.id);
    ELSE
        k := COALESCE(NEW.issuer_id,OLD.issuer_id);
    END IF;
    FOR link IN SELECT r.project_id,r.session_id
        FROM checklist.sessions s JOIN checklist.agents_roster_sessions r ON r.session_id=s.id
        WHERE s.machine_id=k ORDER BY r.project_id,r.session_id
    LOOP
        PERFORM checklist.agents_refresh_session(link.project_id,link.session_id);
        PERFORM checklist.agents_refresh_computer(link.project_id,k);
    END LOOP;
    PERFORM checklist.agents_refresh_computer('',k);
    RETURN NULL;
END
$$;

CREATE FUNCTION checklist.agents_ticket_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    target text;
BEGIN
    IF (OLD.trashed OR OLD.purged) IS DISTINCT FROM (NEW.trashed OR NEW.purged) THEN
        UPDATE checklist.agents_received_rows SET visible=NOT (NEW.trashed OR NEW.purged)
        WHERE project_id=NEW.project_id AND sort_task=NEW.id;
    ELSIF (OLD.status_id,OLD.key) IS DISTINCT FROM (NEW.status_id,NEW.key) THEN
        FOR target IN SELECT recipient FROM checklist.agents_ticket_recipients
            WHERE project_id=NEW.project_id AND task_id=NEW.id AND copies>0 ORDER BY recipient
        LOOP
            PERFORM checklist.agents_bump(NEW.project_id,'received',target);
        END LOOP;
    END IF;
    RETURN NULL;
END
$$;

CREATE FUNCTION checklist.agents_status_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    target text;
BEGIN
    IF OLD.category IS DISTINCT FROM NEW.category THEN
        FOR target IN SELECT DISTINCT r.recipient FROM checklist.tickets t
            JOIN checklist.agents_ticket_recipients r ON (r.project_id,r.task_id)=(t.project_id,t.id)
            WHERE t.project_id=NEW.project_id AND t.status_id=NEW.id AND r.copies>0 ORDER BY r.recipient
        LOOP
            PERFORM checklist.agents_bump(NEW.project_id,'received',target);
        END LOOP;
    END IF;
    RETURN NULL;
END
$$;

CREATE TRIGGER agents_delivery_changed AFTER INSERT OR UPDATE OR DELETE ON checklist.deliveries
FOR EACH ROW EXECUTE FUNCTION checklist.agents_delivery_changed();
CREATE TRIGGER agents_message_changed AFTER INSERT OR UPDATE OR DELETE ON checklist.messages
FOR EACH ROW EXECUTE FUNCTION checklist.agents_message_changed();
CREATE TRIGGER agents_session_changed AFTER INSERT OR UPDATE OF details,machine_id,provider,state,last_seen,ended_at
    OR DELETE ON checklist.sessions FOR EACH ROW EXECUTE FUNCTION checklist.agents_session_changed();
CREATE TRIGGER agents_broker_changed AFTER INSERT OR UPDATE OF machine_generation OR DELETE ON checklist.identity_broker_sessions
FOR EACH ROW EXECUTE FUNCTION checklist.agents_session_changed();
CREATE TRIGGER agents_link_changed AFTER INSERT OR UPDATE OR DELETE ON checklist.session_projects
FOR EACH ROW EXECUTE FUNCTION checklist.agents_link_changed();
CREATE TRIGGER agents_issuer_changed AFTER INSERT OR UPDATE OF display_label,generation,revoked_at OR DELETE ON checklist.issuer_bindings
FOR EACH ROW EXECUTE FUNCTION checklist.agents_machine_changed();
CREATE TRIGGER agents_machine_changed AFTER INSERT OR DELETE ON checklist.identity_machines
FOR EACH ROW EXECUTE FUNCTION checklist.agents_machine_changed();
CREATE TRIGGER agents_ticket_changed AFTER UPDATE OF status_id,key,trashed,purged ON checklist.tickets
FOR EACH ROW EXECUTE FUNCTION checklist.agents_ticket_changed();
CREATE TRIGGER agents_status_changed AFTER UPDATE OF category ON checklist.statuses
FOR EACH ROW EXECUTE FUNCTION checklist.agents_status_changed();

DO $$
DECLARE entry record;
BEGIN
    FOR entry IN SELECT project_id,session_id FROM checklist.session_projects ORDER BY project_id,session_id LOOP
        PERFORM checklist.agents_refresh_session(entry.project_id,entry.session_id);
    END LOOP;
    FOR entry IN SELECT project_id,id FROM checklist.messages ORDER BY project_id,id LOOP
        PERFORM checklist.agents_refresh_message(entry.project_id,entry.id);
    END LOOP;
    FOR entry IN SELECT issuer_id FROM checklist.identity_machines ORDER BY issuer_id LOOP
        PERFORM checklist.agents_refresh_computer('',entry.issuer_id);
    END LOOP;
END
$$;
