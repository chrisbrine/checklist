-- Link lifetimes let a worker recover the same recipient set after the
-- transition commits, including when a later edit moves an item to a ticket.
CREATE TABLE checklist.media_terminal_links (
    project_id text COLLATE "C" NOT NULL,
    round_id text COLLATE "C" NOT NULL,
    task_id text COLLATE "C" NOT NULL,
    linked_at timestamptz NOT NULL,
    unlinked_at timestamptz,
    ref_count integer NOT NULL CHECK (ref_count >= 0),
    PRIMARY KEY (project_id,round_id,task_id,linked_at)
);
CREATE UNIQUE INDEX media_terminal_link_current
    ON checklist.media_terminal_links(project_id,round_id,task_id) WHERE unlinked_at IS NULL;
CREATE INDEX media_terminal_link_task
    ON checklist.media_terminal_links(project_id,task_id,round_id,linked_at);
CREATE INDEX media_terminal_trigger_task
    ON checklist.internal_receipts(project_id,subject_id,created_at DESC,id)
    WHERE family='media_terminal_trigger';
CREATE INDEX media_terminal_items
    ON checklist.media_records(project_id,round_id,id) WHERE family='media_item';
CREATE INDEX media_terminal_membership_time
    ON checklist.triage_memberships(project_id,task_id,joined_at DESC);
CREATE INDEX media_terminal_orchestration_time
    ON checklist.triage_orchestrations(project_id,triage_id,started_at DESC);

INSERT INTO checklist.media_terminal_links(project_id,round_id,task_id,linked_at,ref_count)
SELECT project_id,CASE WHEN family='media_round' THEN id ELSE round_id END,
       task_id,'-infinity',count(*)::integer
FROM checklist.media_records
WHERE task_id IS NOT NULL AND (family='media_round' OR (family='media_item' AND round_id IS NOT NULL))
GROUP BY 1,2,3;

CREATE FUNCTION checklist.media_terminal_sync_link() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    prior text;
    next text;
BEGIN
    IF TG_OP<>'INSERT' THEN
        prior := CASE OLD.family WHEN 'media_round' THEN OLD.id WHEN 'media_item' THEN OLD.round_id END;
    END IF;
    IF TG_OP<>'DELETE' THEN
        next := CASE NEW.family WHEN 'media_round' THEN NEW.id WHEN 'media_item' THEN NEW.round_id END;
    END IF;
    IF TG_OP='UPDATE' AND (OLD.project_id,prior,OLD.task_id) IS NOT DISTINCT FROM
                          (NEW.project_id,next,NEW.task_id) THEN RETURN NULL; END IF;
    IF prior IS NOT NULL AND OLD.task_id IS NOT NULL THEN
        UPDATE checklist.media_terminal_links SET ref_count=ref_count-1,
            unlinked_at=CASE WHEN ref_count=1 THEN clock_timestamp() END
        WHERE project_id=OLD.project_id AND round_id=prior AND task_id=OLD.task_id AND unlinked_at IS NULL;
    END IF;
    IF next IS NOT NULL AND NEW.task_id IS NOT NULL THEN
        INSERT INTO checklist.media_terminal_links AS l(project_id,round_id,task_id,linked_at,ref_count)
        VALUES(NEW.project_id,next,NEW.task_id,clock_timestamp(),1)
        ON CONFLICT (project_id,round_id,task_id) WHERE unlinked_at IS NULL
        DO UPDATE SET ref_count=l.ref_count+1;
    END IF;
    RETURN NULL;
END
$$;
CREATE TRIGGER media_terminal_sync_link
AFTER INSERT OR UPDATE OF project_id,id,family,round_id,task_id OR DELETE ON checklist.media_records
FOR EACH ROW EXECUTE FUNCTION checklist.media_terminal_sync_link();

-- A changed receiving grant can only become pickup for work committed before
-- that change. A new generation is never used to reconstruct an older route.
CREATE TABLE checklist.media_terminal_grant_epoch (
    project_id text COLLATE "C" PRIMARY KEY,
    revision bigint NOT NULL
);
CREATE TABLE checklist.media_terminal_grant_changes (
    project_id text COLLATE "C" NOT NULL,
    issuer_id text COLLATE "C" NOT NULL,
    revision bigint NOT NULL,
    PRIMARY KEY (project_id,issuer_id)
);
CREATE FUNCTION checklist.media_terminal_grant_changed() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    scope text := COALESCE(NEW.project_id,OLD.project_id);
    changed_revision bigint;
BEGIN
    IF TG_OP='UPDATE' AND (OLD.generation,OLD.revoked_at,OLD.capabilities,OLD.workspace_id)
        IS NOT DISTINCT FROM (NEW.generation,NEW.revoked_at,NEW.capabilities,NEW.workspace_id) THEN RETURN NULL; END IF;
    INSERT INTO checklist.media_terminal_grant_epoch AS e VALUES(scope,1)
    ON CONFLICT (project_id) DO UPDATE SET revision=e.revision+1
    RETURNING revision INTO changed_revision;
    INSERT INTO checklist.media_terminal_grant_changes AS g
    VALUES (scope,COALESCE(NEW.issuer_id,OLD.issuer_id),changed_revision)
    ON CONFLICT (project_id,issuer_id) DO UPDATE SET revision=excluded.revision;
    RETURN NULL;
END
$$;
CREATE TRIGGER media_terminal_grant_changed
AFTER INSERT OR UPDATE OR DELETE ON checklist.project_grants
FOR EACH ROW EXECUTE FUNCTION checklist.media_terminal_grant_changed();

CREATE INDEX media_terminal_finish_pages
    ON checklist.internal_receipts(project_id,subject_id,(details->>'round'),(details->>'manifest'))
    WHERE family='media_terminal_finish_page';
