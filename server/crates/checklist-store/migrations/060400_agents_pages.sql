-- Read models for the owner Agents view. Source mutations and their scope
-- revisions commit together. Empty project ID is reserved for unlinked computers.
CREATE TABLE checklist.agents_scope_revision (
    project_id text COLLATE "C" NOT NULL,
    family text NOT NULL,
    selector text COLLATE "C" NOT NULL,
    revision bigint NOT NULL,
    PRIMARY KEY (project_id, family, selector)
);

CREATE TABLE checklist.agents_received_rows (
    project_id text COLLATE "C" NOT NULL,
    recipient text COLLATE "C" NOT NULL,
    sort_id text COLLATE "C" NOT NULL,
    message_id text COLLATE "C" NOT NULL,
    sort_task text COLLATE "C" NOT NULL,
    sort_time bigint NOT NULL,
    visible boolean NOT NULL,
    receipt jsonb NOT NULL,
    PRIMARY KEY (project_id, sort_id)
);
CREATE INDEX agents_received_keyset ON checklist.agents_received_rows
    (project_id, recipient, sort_task, sort_time, sort_id) WHERE visible;
CREATE INDEX agents_received_message ON checklist.agents_received_rows(project_id, message_id, recipient);
CREATE INDEX agents_received_recipient_message
    ON checklist.agents_received_rows(project_id, recipient, message_id) WHERE visible;
CREATE INDEX agents_received_ticket
    ON checklist.agents_received_rows(project_id, sort_task, recipient);
CREATE INDEX agents_received_recipient_scopes
    ON checklist.agents_received_rows(recipient, project_id) WHERE visible;
CREATE TABLE checklist.agents_ticket_recipients (
    project_id text COLLATE "C" NOT NULL,
    task_id text COLLATE "C" NOT NULL,
    recipient text COLLATE "C" NOT NULL,
    copies bigint NOT NULL CHECK (copies >= 0),
    PRIMARY KEY (project_id, task_id, recipient)
);
CREATE INDEX agents_message_sender ON checklist.messages(author_session_id, project_id, id)
    WHERE author_session_id IS NOT NULL;

CREATE TABLE checklist.agents_roster_sessions (
    project_id text COLLATE "C" NOT NULL,
    session_id text COLLATE "C" NOT NULL,
    machine_id text COLLATE "C" NOT NULL,
    is_current boolean NOT NULL,
    verified_seen timestamptz,
    item jsonb NOT NULL,
    PRIMARY KEY (project_id, session_id)
);
CREATE INDEX agents_roster_all ON checklist.agents_roster_sessions(project_id, machine_id, session_id);
CREATE INDEX agents_roster_current ON checklist.agents_roster_sessions
    (project_id, machine_id, session_id) WHERE is_current;
CREATE INDEX agents_roster_seen ON checklist.agents_roster_sessions
    (project_id, machine_id, verified_seen DESC NULLS LAST);
CREATE INDEX agents_roster_session_scopes ON checklist.agents_roster_sessions(session_id, project_id);
CREATE INDEX agents_roster_machine_scopes ON checklist.agents_roster_sessions(machine_id, project_id);
CREATE INDEX agents_sessions_machine ON checklist.sessions(machine_id, id);

CREATE TABLE checklist.agents_roster_computers (
    project_id text COLLATE "C" NOT NULL,
    machine_id text COLLATE "C" NOT NULL,
    label text NOT NULL,
    contact timestamptz,
    PRIMARY KEY (project_id, machine_id)
);

CREATE FUNCTION checklist.agents_bump(p text, f text, k text) RETURNS void
LANGUAGE sql AS $$
    INSERT INTO checklist.agents_scope_revision AS r VALUES (p, f, k, 1)
    ON CONFLICT (project_id, family, selector) DO UPDATE SET revision=r.revision+1
$$;

CREATE FUNCTION checklist.agents_refresh_computer(p text, k text) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    linked boolean;
    seen timestamptz;
    label text;
    contact timestamptz;
BEGIN
    IF p='' THEN
        linked := NOT EXISTS (SELECT FROM checklist.agents_roster_sessions WHERE machine_id=k LIMIT 1);
    ELSE
        SELECT verified_seen INTO seen FROM checklist.agents_roster_sessions
        WHERE project_id=p AND machine_id=k ORDER BY verified_seen DESC NULLS LAST LIMIT 1;
        linked := FOUND;
    END IF;
    IF k='unknown' THEN
        label := 'Computer unknown';
    ELSE
        SELECT COALESCE(NULLIF(left(i.display_label,128),''),'Computer'),greatest(i.created_at,seen)
        INTO label,contact
        FROM checklist.identity_machines m JOIN checklist.issuer_bindings i ON i.id=m.issuer_id
        WHERE i.id=k AND i.kind='machine' AND i.revoked_at IS NULL;
    END IF;
    IF linked AND label IS NOT NULL AND NOT (p='' AND k='unknown') THEN
        INSERT INTO checklist.agents_roster_computers AS c VALUES (p,k,label,contact)
        ON CONFLICT (project_id,machine_id) DO UPDATE SET label=excluded.label,contact=excluded.contact
        WHERE (c.label,c.contact) IS DISTINCT FROM (excluded.label,excluded.contact);
    ELSE
        DELETE FROM checklist.agents_roster_computers WHERE project_id=p AND machine_id=k;
    END IF;
    IF FOUND THEN
        PERFORM checklist.agents_bump(p,'computers','');
    END IF;
END
$$;

CREATE FUNCTION checklist.agents_refresh_session(p text, k text) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    old_row checklist.agents_roster_sessions%ROWTYPE;
    new_row checklist.agents_roster_sessions%ROWTYPE;
    status text;
    machine_label text;
    provider text;
    changed boolean;
BEGIN
    SELECT * INTO old_row FROM checklist.agents_roster_sessions WHERE project_id=p AND session_id=k;
    SELECT p,s.id,COALESCE(i.id,'unknown'),
           s.ended_at IS NULL AND s.state IN ('active','connected','current'),
           CASE WHEN i.generation=b.machine_generation THEN s.last_seen END,
           CASE WHEN s.state IN ('active','connected','current')
                THEN CASE WHEN s.ended_at IS NULL THEN 'current' ELSE 'ended' END
                ELSE left(s.state,64) END,
           COALESCE(NULLIF(left(s.details->>'label',128),''),initcap(left(s.provider,64)) || ' · ' || left(s.id,8)),
           left(s.provider,64)
    INTO new_row.project_id,new_row.session_id,new_row.machine_id,new_row.is_current,
         new_row.verified_seen,status,machine_label,provider
    FROM checklist.sessions s
    LEFT JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
    LEFT JOIN checklist.identity_machines m ON m.issuer_id=s.machine_id AND b.session_id IS NOT NULL
    LEFT JOIN checklist.issuer_bindings i ON i.id=m.issuer_id AND i.kind='machine'
        AND i.revoked_at IS NULL AND i.id<>'unknown'
    WHERE s.id=k AND (
        EXISTS (SELECT FROM checklist.session_projects WHERE project_id=p AND session_id=k)
        OR EXISTS (SELECT FROM checklist.agents_received_rows WHERE project_id=p AND recipient=k AND visible)
    );
    IF new_row.session_id IS NOT NULL THEN
        new_row.item := jsonb_build_object('session_id',k,'machine_id',NULLIF(new_row.machine_id,'unknown'),'label',machine_label,
            'provider',provider,'state',status,'last_observed_at',new_row.verified_seen,
            'observation_state',CASE WHEN new_row.verified_seen IS NULL THEN 'unknown' ELSE 'observed' END);
        INSERT INTO checklist.agents_roster_sessions AS s SELECT new_row.*
        ON CONFLICT (project_id,session_id) DO UPDATE SET machine_id=excluded.machine_id,
            is_current=excluded.is_current,verified_seen=excluded.verified_seen,item=excluded.item
        WHERE (s.machine_id,s.is_current,s.verified_seen,s.item) IS DISTINCT FROM
              (excluded.machine_id,excluded.is_current,excluded.verified_seen,excluded.item);
    ELSE
        DELETE FROM checklist.agents_roster_sessions WHERE project_id=p AND session_id=k;
    END IF;
    changed := FOUND;
    IF NOT changed THEN RETURN; END IF;
    IF old_row.machine_id IS NOT NULL THEN
        PERFORM checklist.agents_bump(p,'sessions',old_row.machine_id);
        IF old_row.is_current THEN PERFORM checklist.agents_bump(p,'current',old_row.machine_id); END IF;
        PERFORM checklist.agents_refresh_computer(p,old_row.machine_id);
        PERFORM checklist.agents_refresh_computer('',old_row.machine_id);
    END IF;
    IF new_row.machine_id IS NOT NULL AND new_row.machine_id IS DISTINCT FROM old_row.machine_id THEN
        PERFORM checklist.agents_bump(p,'sessions',new_row.machine_id);
        PERFORM checklist.agents_refresh_computer(p,new_row.machine_id);
        PERFORM checklist.agents_refresh_computer('',new_row.machine_id);
    END IF;
    IF new_row.is_current AND (new_row.machine_id IS DISTINCT FROM old_row.machine_id
                              OR old_row.is_current IS DISTINCT FROM true) THEN
        PERFORM checklist.agents_bump(p,'current',new_row.machine_id);
    END IF;
END
$$;

CREATE FUNCTION checklist.agents_received_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP<>'INSERT' AND OLD.visible AND OLD.sort_task<>''
        AND (TG_OP='DELETE' OR NOT NEW.visible
             OR (OLD.project_id,OLD.sort_task,OLD.recipient) IS DISTINCT FROM
                (NEW.project_id,NEW.sort_task,NEW.recipient)) THEN
        UPDATE checklist.agents_ticket_recipients SET copies=copies-1
        WHERE (project_id,task_id,recipient)=(OLD.project_id,OLD.sort_task,OLD.recipient);
    END IF;
    IF TG_OP<>'DELETE' AND NEW.visible AND NEW.sort_task<>''
        AND (TG_OP='INSERT' OR NOT OLD.visible
             OR (OLD.project_id,OLD.sort_task,OLD.recipient) IS DISTINCT FROM
                (NEW.project_id,NEW.sort_task,NEW.recipient)) THEN
        INSERT INTO checklist.agents_ticket_recipients AS r
        VALUES (NEW.project_id,NEW.sort_task,NEW.recipient,1)
        ON CONFLICT (project_id,task_id,recipient) DO UPDATE SET copies=r.copies+1;
    END IF;
    IF TG_OP<>'INSERT' AND OLD.visible THEN
        PERFORM checklist.agents_bump(OLD.project_id,'received',OLD.recipient);
        PERFORM checklist.agents_refresh_session(OLD.project_id,OLD.recipient);
    END IF;
    IF TG_OP<>'DELETE' AND NEW.visible THEN
        IF TG_OP='INSERT' OR NOT OLD.visible
            OR (NEW.project_id,NEW.recipient) IS DISTINCT FROM (OLD.project_id,OLD.recipient) THEN
            PERFORM checklist.agents_bump(NEW.project_id,'received',NEW.recipient);
            PERFORM checklist.agents_refresh_session(NEW.project_id,NEW.recipient);
        END IF;
    END IF;
    RETURN NULL;
END
$$;
CREATE TRIGGER agents_received_changed AFTER INSERT OR UPDATE OR DELETE ON checklist.agents_received_rows
FOR EACH ROW EXECUTE FUNCTION checklist.agents_received_changed();

CREATE FUNCTION checklist.agents_delivery_receipt(d checklist.deliveries) RETURNS jsonb
LANGUAGE sql STABLE AS $$
    SELECT jsonb_build_object(
        'recipient_session_id',d.recipient_session_id,
        'recipient_generation',CASE WHEN d.state<>'quarantined'
            OR d.details ? 'recipient_authorization_generation' THEN d.recipient_generation::text END,
        'delivery_id',d.id,'routing_id',NULL,'state',CASE
            WHEN d.state='queued' AND d.details ? 'claude_observation_failures' THEN 'delivery_uncertain'
            WHEN d.state='queued' AND d.details->>'host_status' IN ('held','refused','expired') THEN d.details->>'host_status'
            WHEN d.state='queued' AND d.external_outcome='delivered' THEN 'relayed'
            WHEN d.state='queued' AND d.external_outcome='definitively_refused' THEN 'refused'
            WHEN d.state='queued' AND d.external_outcome='unknown' THEN 'uncertain'
            ELSE left(d.state,64) END,
        'transport_outcome',d.external_outcome,'recorded_at',d.created_at,'updated_at',d.updated_at,
        'acknowledged_at',d.acknowledged_at)
$$;

CREATE FUNCTION checklist.agents_refresh_delivery(p text, k text) RETURNS void
LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO checklist.agents_received_rows AS r
    SELECT m.project_id,d.recipient_session_id,'d:'||d.id,m.id,COALESCE(m.task_id,''),
           -(extract(epoch FROM m.created_at)*1000000)::bigint,
           NOT COALESCE(t.purged OR t.trashed,false),checklist.agents_delivery_receipt(d)
    FROM checklist.deliveries d JOIN checklist.messages m ON (m.project_id,m.id)=(d.project_id,d.message_id)
    LEFT JOIN checklist.tickets t ON (t.project_id,t.id)=(m.project_id,m.task_id)
    WHERE d.project_id=p AND d.id=k
        AND NOT COALESCE(m.details->'canonical_record_invalid'='true'::jsonb,false)
        AND NOT COALESCE(d.details->'canonical_record_invalid'='true'::jsonb,false)
    ON CONFLICT (project_id,sort_id) DO UPDATE
    SET recipient=excluded.recipient,message_id=excluded.message_id,sort_task=excluded.sort_task,
        sort_time=excluded.sort_time,visible=excluded.visible,receipt=excluded.receipt;
    IF NOT FOUND THEN
        DELETE FROM checklist.agents_received_rows WHERE project_id=p AND sort_id='d:'||k;
    END IF;
END
$$;

CREATE FUNCTION checklist.agents_delivery_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP<>'INSERT' AND (TG_OP='DELETE' OR (OLD.project_id,OLD.id) IS DISTINCT FROM (NEW.project_id,NEW.id)) THEN
        PERFORM checklist.agents_refresh_delivery(OLD.project_id,OLD.id);
    END IF;
    IF TG_OP<>'DELETE' THEN PERFORM checklist.agents_refresh_delivery(NEW.project_id,NEW.id); END IF;
    RETURN NULL;
END
$$;

CREATE FUNCTION checklist.agents_refresh_message(p text, k text) RETURNS void
LANGUAGE plpgsql AS $$
DECLARE
    delivery text;
BEGIN
    -- Omission IDs retain the source array ordinal and the original receipt.
    DELETE FROM checklist.agents_received_rows
    WHERE project_id=p AND message_id=k AND left(sort_id,2)='r:';
    INSERT INTO checklist.agents_received_rows
    SELECT m.project_id,o.value->>'recipient_session_id','r:'||m.id||':'||o.ordinal,m.id,COALESCE(m.task_id,''),
           -(extract(epoch FROM m.created_at)*1000000)::bigint,NOT COALESCE(t.purged OR t.trashed,false),
           jsonb_build_object('recipient_session_id',o.value->>'recipient_session_id',
               'recipient_generation',CASE WHEN o.value->>'binding_authorization_generation' ~ '^[1-9][0-9]{0,18}$'
                   THEN o.value->>'binding_authorization_generation' END,
               'delivery_id',NULL,'routing_id','r:'||m.id||':'||o.ordinal,
               'state','not_delivered_binding_stale','transport_outcome',NULL,
               'recorded_at',m.created_at,'updated_at',NULL,'acknowledged_at',NULL)
    FROM checklist.messages m
    LEFT JOIN checklist.tickets t ON (t.project_id,t.id)=(m.project_id,m.task_id)
    CROSS JOIN LATERAL jsonb_array_elements(
        CASE WHEN jsonb_typeof(m.details->'delivery_omissions')='array'
             THEN m.details->'delivery_omissions' ELSE '[]'::jsonb END
    ) WITH ORDINALITY AS o(value,ordinal)
    WHERE m.project_id=p AND m.id=k
        AND NOT COALESCE(m.details->'canonical_record_invalid'='true'::jsonb,false)
        AND jsonb_typeof(o.value->'recipient_session_id')='string'
        AND o.value->>'state'='not_delivered_binding_stale'
        AND (NOT o.value ? 'project_id' OR jsonb_typeof(o.value->'project_id')='string'
             AND o.value->>'project_id' COLLATE "C"=m.project_id)
        AND (NOT o.value ? 'message_id' OR jsonb_typeof(o.value->'message_id')='string'
             AND o.value->>'message_id' COLLATE "C"=m.id);
    FOR delivery IN SELECT id FROM checklist.deliveries WHERE project_id=p AND message_id=k ORDER BY id LOOP
        PERFORM checklist.agents_refresh_delivery(p,delivery);
    END LOOP;
END
$$;

CREATE FUNCTION checklist.agents_message_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP<>'INSERT' AND (TG_OP='DELETE' OR (OLD.project_id,OLD.id) IS DISTINCT FROM (NEW.project_id,NEW.id)) THEN
        PERFORM checklist.agents_refresh_message(OLD.project_id,OLD.id);
    END IF;
    IF TG_OP<>'DELETE' THEN PERFORM checklist.agents_refresh_message(NEW.project_id,NEW.id); END IF;
    RETURN NULL;
END
$$;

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
